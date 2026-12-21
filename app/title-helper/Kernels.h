constexpr char kShaders[] = R"MSL(
#include <metal_stdlib>
#include <metal_simdgroup_matrix>
using namespace metal;

inline float bf(ushort value) {
    return as_type<float>(uint(value) << 16);
}

inline float qvalue(uint packed, uint column, float scale, float bias) {
    return float((packed >> ((column & 7) * 4)) & 15) * scale + bias;
}

kernel void embed(device const uint *ids, device float *out,
                  device const uint *weights, device const ushort *scales, device const ushort *biases,
                  uint i [[thread_position_in_grid]]) {
    uint at = ids[i / 1024] * 1024 + i % 1024;
    out[i] = qvalue(weights[at / 8], at, bf(scales[at / 64]), bf(biases[at / 64]));
}

kernel void matvec(device const float *x, device float *out, device const uint *weights,
                   device const ushort *scales, device const ushort *biases, constant uint3 &dims,
                   uint i [[thread_position_in_grid]], uint lane [[thread_index_in_simdgroup]]) {
    uint cols = dims.x, row = i / 32;
    float acc = 0;
    for (uint j = lane * 8; j < cols; j += 256) {
        uint index = row * cols + j;
        uint word = weights[index / 8];
        float scale = bf(scales[index / 64]), bias = bf(biases[index / 64]);
        for (uint k = 0; k < 8; ++k) acc += x[j+k] * qvalue(word, k, scale, bias);
    }
    acc = simd_sum(acc);
    if (lane == 0) out[row] = acc;
}

kernel void matmul(device const float *x, device float *out, device const uint *weights,
                   device const ushort *scales, device const ushort *biases, constant uint3 &dims,
                   uint2 tile [[threadgroup_position_in_grid]], uint t [[thread_index_in_threadgroup]],
                   uint simd [[simdgroup_index_in_threadgroup]]) {
    threadgroup float a[1024];
    threadgroup float b[1024];
    uint cols = dims.x, rows = dims.y, tokens = dims.z;
    uint xrow = tile.y * 32 + t / 4, wrow = tile.x * 32 + t / 4;
    uint ax = simd / 2 * 16, bx = simd % 2 * 16;
    simdgroup_float8x8 c[2][2];
    for (uint m = 0; m < 2; ++m) for (uint n = 0; n < 2; ++n)
        c[m][n] = make_filled_simdgroup_matrix<float,8,8>(0.0f);
    for (uint j = 0; j < cols; j += 32) {
        uint k = j + t % 4 * 8;
        uint index = wrow * cols + k;
        uint word = weights[index / 8];
        float scale = bf(scales[index / 64]), bias = bf(biases[index / 64]);
        threadgroup_barrier(mem_flags::mem_threadgroup);
        for (uint r = 0; r < 8; ++r) {
            a[t * 8 + r] = xrow < tokens ? x[xrow * cols + k + r] : 0;
            b[t * 8 + r] = qvalue(word,r,scale,bias);
        }
        threadgroup_barrier(mem_flags::mem_threadgroup);
        for (uint r = 0; r < 32; r += 8) {
            simdgroup_float8x8 lhs[2], rhs[2];
            for (uint v = 0; v < 2; ++v) {
                simdgroup_load(lhs[v], a + (ax + 8*v) * 32 + r, 32);
                simdgroup_load(rhs[v], b + (bx + 8*v) * 32 + r, 32, ulong2(0), true);
            }
            for (uint m = 0; m < 2; ++m) for (uint n = 0; n < 2; ++n)
                simdgroup_multiply_accumulate(c[m][n], lhs[m], rhs[n], c[m][n]);
        }
    }
    for (uint m = 0; m < 2; ++m) for (uint n = 0; n < 2; ++n) {
        uint at = (tile.y * 32 + ax + m*8) * rows + tile.x * 32 + bx + n*8;
        simdgroup_store(c[m][n], out + at, rows);
    }
}

kernel void norm(device const float *x, device float *out, device const ushort *weight,
                 uint i [[thread_position_in_grid]], uint lane [[thread_index_in_simdgroup]]) {
    uint row = i / 32 * 1024;
    float sum = 0;
    for (uint j = lane; j < 1024; j += 32) sum += x[row+j] * x[row+j];
    float scale = rsqrt(simd_sum(sum) / 1024.0f + 1.0e-6f);
    for (uint j = lane; j < 1024; j += 32) out[row+j] = x[row+j] * scale * bf(weight[j]);
}

kernel void rotate(device float *x, device const ushort *norm, constant uint2 &args,
                   uint i [[thread_position_in_grid]], uint lane [[thread_index_in_simdgroup]]) {
    uint row = i / 32 * 128, position = args.x + i / 32 / args.y;
    float sum = 0;
    for (uint j = lane; j < 128; j += 32) sum += x[row+j] * x[row+j];
    float scale = rsqrt(simd_sum(sum) / 128.0f + 1.0e-6f);
    for (uint j = lane; j < 64; j += 32) {
        float theta = float(position) * pow(1.0e6f, -float(j) / 64.0f);
        float a = x[row+j] * scale * bf(norm[j]), b = x[row+j+64] * scale * bf(norm[j+64]);
        x[row+j] = a * cos(theta) - b * sin(theta);
        x[row+j+64] = b * cos(theta) + a * sin(theta);
    }
}

kernel void cache_kv(device const float *k, device const float *v, device half *cache,
                     uint i [[thread_position_in_grid]]) {
    uint p = i / 1024 * 2048 + i % 1024;
    cache[p] = half(k[i]);
    cache[p + 1024] = half(v[i]);
}

kernel void attend(device const float4 *q, device const half4 *cache, device float4 *out,
                   constant uint &base, uint i [[thread_position_in_grid]], uint lane [[thread_index_in_simdgroup]]) {
    uint head = i / 32, token = base + head / 16;
    float4 query = q[i] * rsqrt(128.0f);
    float4 acc = 0;
    float high = -INFINITY, total = 0;
    for (uint j = 0; j <= token; ++j) {
        uint index = j * 512 + (head % 16 / 2) * 32 + lane;
        float score = simd_sum(dot(query, float4(cache[index])));
        float peak = max(high, score);
        float old = exp(high - peak), coeff = exp(score - peak);
        acc = acc * old + float4(cache[index + 256]) * coeff;
        total = total * old + coeff;
        high = peak;
    }
    out[i] = acc / total;
}

kernel void add_to(device float *x, device const float *y, uint i [[thread_position_in_grid]]) {
    x[i] += y[i];
}

kernel void gate_mul(device float *gate, device const float *up, uint i [[thread_position_in_grid]]) {
    gate[i] = up[i] * gate[i] / (1.0f + exp(-gate[i]));
}
)MSL";
