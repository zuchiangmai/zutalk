#import <Foundation/Foundation.h>
#import <Metal/Metal.h>
#include "Kernels.h"
#include <CommonCrypto/CommonDigest.h>
#include <algorithm>
#include <array>
#include <cmath>
#include <cstdio>
#include <cstdlib>
#include <future>
#include <memory>
#include <string>
#include <vector>
#include <sys/stat.h>

namespace {
constexpr int kPromptLimit = 768;
constexpr int kMaxTokens = 26;
constexpr int kBatch = 128;
constexpr int kHidden = 1024;
constexpr int kVocabulary = 151936;
constexpr int kLayers = 28;
constexpr size_t kRequestBytes = 8192;
constexpr size_t kTextScalars = 512;
constexpr uint32_t kEnd = 151643;
constexpr uint32_t kStartMessage = 151644;
constexpr uint32_t kEndMessage = 151645;
constexpr uint32_t kStartThink = 151667;
constexpr uint32_t kEndThink = 151668;

void require(bool ok) {
    if (!ok)
        throw EXIT_FAILURE;
}

void verifyDigest(const void *buffer, size_t size, const char *digest) {
    uint8_t sha[CC_SHA256_DIGEST_LENGTH];
    CC_SHA256(buffer, static_cast<CC_LONG>(size), sha);
    char hex[2 * CC_SHA256_DIGEST_LENGTH + 1];
    for (size_t i = 0; i < sizeof(sha); ++i)
        snprintf(hex + 2 * i, 3, "%02x", sha[i]);
    require(strcmp(hex, digest) == 0);
}

void readVerified(NSString *directory, NSString *name, void *buffer, size_t size, const char *digest) {
    NSString *path = [directory stringByAppendingPathComponent:name];
    std::unique_ptr<FILE, decltype(&fclose)> file(fopen(path.fileSystemRepresentation, "rb"), fclose);
    struct stat info;
    require(file && fstat(fileno(file.get()), &info) == 0 && S_ISREG(info.st_mode) &&
            info.st_size == static_cast<off_t>(size));
    require(fread(buffer, 1, size, file.get()) == size);
    verifyDigest(buffer, size, digest);
}

constexpr size_t kTableWords = 256 + 2 * (kEnd - 256);
constexpr size_t kPatternBytes = 110;
constexpr size_t kTableBytes = kTableWords * sizeof(uint32_t) + kPatternBytes;
constexpr auto kTableDigest = "893f89e8ed6726c62e373090e8b19f865cc516c0203d7d4d7cb8840e8d79a3cf";

int packTokenizer(NSString *directory) {
    auto data = [NSMutableData dataWithLength:11422654];
    readVerified(directory, @"tokenizer.json", data.mutableBytes, data.length,
                 "aeb13307a71acd8fe81861d94ad54ab689df773318809eed3cbe794b4492dae4");
    NSDictionary *spec = [NSJSONSerialization JSONObjectWithData:data options:0 error:nullptr];
    NSString *pattern = spec[@"pre_tokenizer"][@"pretokenizers"][0][@"pattern"][@"Regex"];
    NSDictionary *vocab = spec[@"model"][@"vocab"];
    NSArray *rules = spec[@"model"][@"merges"];
    require(vocab.count == kEnd && rules.count == kEnd - 256);
    std::vector<uint32_t> table;
    table.reserve(kTableWords);
    unsigned next = 256;
    for (unsigned i = 0; i < 256; ++i) {
        unichar ch = (i >= 33 && i <= 126) || (i >= 161 && i <= 172) || i >= 174 ? i : next++;
        NSString *symbol = [NSString stringWithCharacters:&ch length:1];
        table.push_back([vocab[symbol] unsignedIntValue]);
    }
    for (NSArray *rule in rules) {
        table.push_back([vocab[rule[0]] unsignedIntValue]);
        table.push_back([vocab[rule[1]] unsignedIntValue]);
    }
    auto packed = [NSMutableData dataWithBytes:table.data() length:table.size() * sizeof(uint32_t)];
    [packed appendData:[pattern dataUsingEncoding:NSUTF8StringEncoding]];
    require(packed.length == kTableBytes);
    verifyDigest(packed.bytes, packed.length, kTableDigest);
    require(fwrite(packed.bytes, 1, packed.length, stdout) == packed.length);
    return 0;
}

using Tokens = std::vector<uint32_t>;
class Tokenizer {
    static constexpr size_t kAlphabet = 256;
    static constexpr size_t kIndexBits = 18;
    static constexpr size_t kSlots = 1 << kIndexBits;
    static_assert(kSlots > kEnd);
    std::array<char, kAlphabet> symbols;
    std::vector<uint32_t> table;
    std::vector<uint32_t> index;
    NSRegularExpression *splitter;

    size_t children(uint32_t token) const { return kAlphabet + 2 * (token - kAlphabet); }

    size_t slot(uint32_t a, uint32_t b) const {
        uint64_t key = (uint64_t(a) << 32) | b;
        size_t i = (key * 0x9e3779b97f4a7c15ULL) >> (64 - kIndexBits);
        while (index[i] != kEnd) {
            size_t offset = children(index[i]);
            if (table[offset] == a && table[offset + 1] == b)
                break;
            i = (i + 1) & (kSlots - 1);
        }
        return i;
    }

    void append(uint32_t token, std::string &value) const {
        if (token < kAlphabet) {
            value += symbols[token];
            return;
        }
        size_t offset = children(token);
        append(table[offset], value);
        append(table[offset + 1], value);
    }

    void encode(NSString *string, Tokens &out) const {
        NSString *nfc = string.precomposedStringWithCanonicalMapping;
        for (NSTextCheckingResult *match in [splitter matchesInString:nfc
                                                              options:0
                                                                range:NSMakeRange(0, nfc.length)]) {
            NSData *utf8 = [[nfc substringWithRange:match.range] dataUsingEncoding:NSUTF8StringEncoding];
            const auto *p = static_cast<const uint8_t *>(utf8.bytes);
            Tokens ids;
            for (size_t i = 0; i < utf8.length; ++i)
                ids.push_back(table[p[i]]);
            while (ids.size() > 1) {
                size_t pos = 0;
                uint32_t token = kEnd;
                for (size_t i = 1; i < ids.size(); ++i) {
                    auto merged = index[slot(ids[i - 1], ids[i])];
                    if (merged < token) {
                        pos = i;
                        token = merged;
                    }
                }
                if (!pos)
                    break;
                ids[pos - 1] = token;
                ids.erase(ids.begin() + pos);
            }
            out.insert(out.end(), ids.begin(), ids.end());
        }
    }

public:
    explicit Tokenizer(NSString *directory) {
        @autoreleasepool {
            table.resize((kTableBytes + 3) / 4);
            readVerified(directory, @"tokenizer.bin", table.data(), kTableBytes, kTableDigest);
            NSString *pattern = [[NSString alloc] initWithBytes:table.data() + kTableWords
                                                       length:kPatternBytes
                                                     encoding:NSUTF8StringEncoding];
            splitter = [NSRegularExpression regularExpressionWithPattern:pattern options:0 error:nullptr];
            require(splitter != nil);
            for (unsigned i = 0; i < kAlphabet; ++i)
                symbols[table[i]] = static_cast<char>(i);
            index.assign(kSlots, kEnd);
            for (uint32_t token = kAlphabet; token < kEnd; ++token) {
                size_t offset = children(token);
                size_t i = slot(table[offset], table[offset + 1]);
                if (index[i] == kEnd)
                    index[i] = token;
            }
        }
    }

    Tokens prompt(NSString *text, bool zh) const {
        Tokens result{kStartMessage};
        encode(zh ? @"system\n你是录音标题编辑。" : @"system\nYou write concise titles for recordings.",
               result);
        result.push_back(kEndMessage);
        encode(@"\n", result);
        result.push_back(kStartMessage);
        NSString *user =
            zh ? @"user\n录音文字：\n%@"
                 @"\n\n用原文中的关键词为录音取一个具体的中文短标题，突出讨论对象和问题，限16字以内。不编造事实，不含人名、编号、金额。仅输出标题。"
               : @"user\nTranscript:\n%@\n\nUse the original wording to name the main subject and issue in one short "
                 @"English noun phrase. Preserve uncertainty. No invented details, names or numbers. Title only.";
        if (!zh && [text componentsSeparatedByString:@"\n"].count >= 6)
            user = @"user\nTranscript excerpts:\n%@\n\nWrite one 3-6 word English title. Use specific recurring "
                    @"keywords from the transcript. No sentences, names or numbers. Return the title only.";
        encode([NSString stringWithFormat:user, text], result);
        result.push_back(kEndMessage);
        encode(@"\n", result);
        result.push_back(kStartMessage);
        encode(@"assistant\n", result);
        result.push_back(kStartThink);
        encode(@"\n\n", result);
        result.push_back(kEndThink);
        encode(@"\n\n", result);
        require(result.size() <= kPromptLimit);
        return result;
    }

    NSString *decode(const Tokens &tokens) const {
        std::string value;
        for (auto t : tokens)
            append(t, value);
        return [[NSString alloc] initWithBytes:value.data()
                                        length:value.size()
                                      encoding:NSUTF8StringEncoding];
    }
};

using Buffer = id<MTLBuffer>;
using Pipeline = id<MTLComputePipelineState>;

struct Matrix {
    size_t weight, scales, biases;
};

struct Layer {
    size_t inputNorm, postNorm, queryNorm, keyNorm;
    Matrix query, key, value, output, gate, up, down;
};

struct Model {
    Buffer weights;
    Matrix embedding;
    std::array<Layer, kLayers> layers;
    size_t norm;

    explicit Model(NSString *directory) {
        @autoreleasepool {
            std::array<uint8_t, 937> config;
            readVerified(directory, @"config.json", config.data(), config.size(),
                         "15d3ac26c043ae477273ed5802ee0f0b33bb14f18c9d3dd70910c02d906e3f1f");
            auto device = MTLCreateSystemDefaultDevice();
            require(device && [device supportsFamily:MTLGPUFamilyApple7]);
            weights = [device newBufferWithLength:335450584 options:MTLResourceStorageModeShared];
            require(weights != nil);
            readVerified(directory, @"model.safetensors", weights.contents, weights.length,
                         "392e8d466d56100ada00eb82031fb854297fc9e389b7d303eba3af114e87bce2");
            uint64_t size;
            memcpy(&size, weights.contents, sizeof(size));
            auto header = [NSData dataWithBytes:static_cast<char *>(weights.contents) + sizeof(size)
                                         length:size];
            NSDictionary *index = [NSJSONSerialization JSONObjectWithData:header options:0 error:nullptr];
            auto offset = [&](const std::string &name) -> size_t {
                NSNumber *location = index[@(name.c_str())][@"data_offsets"][0];
                require(location != nil);
                return size + sizeof(size) + location.unsignedLongLongValue;
            };
            auto matrix = [&](const std::string &name) {
                return Matrix{offset(name + ".weight"), offset(name + ".scales"), offset(name + ".biases")};
            };
            embedding = matrix("model.embed_tokens");
            norm = offset("model.norm.weight");
            for (int i = 0; i < kLayers; ++i) {
                auto prefix = "model.layers." + std::to_string(i) + ".";
                auto attn = prefix + "self_attn.";
                layers[i] = Layer{offset(prefix + "input_layernorm.weight"),
                                  offset(prefix + "post_attention_layernorm.weight"),
                                  offset(attn + "q_norm.weight"),
                                  offset(attn + "k_norm.weight"),
                                  matrix(attn + "q_proj"),
                                  matrix(attn + "k_proj"),
                                  matrix(attn + "v_proj"),
                                  matrix(attn + "o_proj"),
                                  matrix(prefix + "mlp.gate_proj"),
                                  matrix(prefix + "mlp.up_proj"),
                                  matrix(prefix + "mlp.down_proj")};
            }
        }
    }
};

struct Binding {
    Buffer buffer;
    size_t offset;
    Binding(Buffer b, size_t o = 0) : buffer(b), offset(o) {}
};

class Decoder {
    id<MTLDevice> device;
    id<MTLCommandQueue> queue;
    id<MTLComputeCommandEncoder> encoder;
    Model model;
    Pipeline embed, matvec, matmul, norm, rotate, cacheKV, attend, add, gateMul;
    Buffer hidden, tmp, post, q, k, v, attended, gate, up, kv, logits, tokens;
    uint32_t offset = 0, count = 0;
    size_t capacity;

    Buffer allocate(size_t bytes) {
        Buffer buffer = [device newBufferWithLength:bytes options:MTLResourceStorageModeShared];
        require(buffer != nil);
        return buffer;
    }

    void dispatch(Pipeline pipeline, std::initializer_list<Binding> bindings, uint32_t threads,
                  std::array<uint32_t, 4> params = {}, uint32_t tiles = 0) {
        [encoder setComputePipelineState:pipeline];
        size_t i = 0;
        for (auto &binding : bindings) {
            [encoder setBuffer:binding.buffer offset:binding.offset atIndex:i++];
        }
        [encoder setBytes:params.data() length:sizeof(params) atIndex:i];
        if (tiles) {
            [encoder dispatchThreadgroups:MTLSizeMake(threads / 32, tiles, 1)
                    threadsPerThreadgroup:MTLSizeMake(128, 1, 1)];
        } else {
            [encoder dispatchThreads:MTLSizeMake(threads, 1, 1) threadsPerThreadgroup:MTLSizeMake(128, 1, 1)];
        }
    }

    void project(Buffer x, Buffer result, Matrix matrix, uint32_t cols, uint32_t rows) {
        dispatch(count == 1 ? matvec : matmul,
                 {x,
                  result,
                  {model.weights, matrix.weight},
                  {model.weights, matrix.scales},
                  {model.weights, matrix.biases}},
                 count == 1 ? rows * 32 : rows, {cols, rows, count}, count == 1 ? 0 : (count + 31) / 32);
    }

    void pass(uint32_t index) {
        auto &layer = model.layers[index];
        size_t start = index * capacity * 2 * kHidden * sizeof(uint16_t);
        dispatch(norm, {hidden, tmp, {model.weights, layer.inputNorm}}, count * 32);
        project(tmp, q, layer.query, kHidden, 2048);
        project(tmp, k, layer.key, kHidden, kHidden);
        project(tmp, v, layer.value, kHidden, kHidden);
        dispatch(rotate, {q, {model.weights, layer.queryNorm}}, count * 16 * 32, {offset, 16});
        dispatch(rotate, {k, {model.weights, layer.keyNorm}}, count * 8 * 32, {offset, 8});
        dispatch(cacheKV, {k, v, {kv, start + offset * 2 * kHidden * sizeof(uint16_t)}}, count * kHidden);
        dispatch(attend, {q, {kv, start}, attended}, count * 16 * 32, {offset});
        project(attended, post, layer.output, 2048, kHidden);
        dispatch(add, {hidden, post}, count * kHidden);
        dispatch(norm, {hidden, tmp, {model.weights, layer.postNorm}}, count * 32);
        project(tmp, gate, layer.gate, kHidden, 3072);
        project(tmp, up, layer.up, kHidden, 3072);
        dispatch(gateMul, {gate, up}, count * 3072);
        project(gate, post, layer.down, 3072, kHidden);
        dispatch(add, {hidden, post}, count * kHidden);
    }

    void forward(const uint32_t *input, uint32_t n, bool final) {
        @autoreleasepool {
            require(offset + n <= capacity && n > 0 && n <= kBatch);
            require([NSProcessInfo processInfo].thermalState < NSProcessInfoThermalStateSerious);
            auto command = [queue commandBuffer];
            encoder = [command computeCommandEncoder];
            require(encoder != nil);
            memcpy(tokens.contents, input, n * sizeof(uint32_t));
            auto &e = model.embedding;
            count = n;
            dispatch(embed,
                     {tokens,
                      hidden,
                      {model.weights, e.weight},
                      {model.weights, e.scales},
                      {model.weights, e.biases}},
                     count * kHidden);
            for (int i = 0; i < kLayers; ++i)
                pass(i);
            if (final) {
                dispatch(norm,
                         {{hidden, (n - 1) * kHidden * sizeof(float)}, tmp, {model.weights, model.norm}}, 32);
                count = 1;
                project(tmp, logits, e, kHidden, kVocabulary);
            }
            [encoder endEncoding];
            encoder = nil;
            [command commit];
            [command waitUntilCompleted];
            require(command.status == MTLCommandBufferStatusCompleted);
            offset += n;
        }
    }

public:
    Decoder(Model loaded, size_t length)
        : device(loaded.weights.device), queue([device newCommandQueue]), model(std::move(loaded)),
          capacity(length + kMaxTokens) {
        auto library = [device newLibraryWithSource:@(kShaders) options:nil error:nullptr];
        require(library != nil);
        auto pipeline = [&](NSString *name) -> Pipeline {
            auto fn = [library newFunctionWithName:name];
            require(fn != nil);
            Pipeline p = [device newComputePipelineStateWithFunction:fn error:nullptr];
            require(p != nil && p.threadExecutionWidth == 32);
            return p;
        };
        embed = pipeline(@"embed");
        matvec = pipeline(@"matvec");
        matmul = pipeline(@"matmul");
        norm = pipeline(@"norm");
        rotate = pipeline(@"rotate");
        cacheKV = pipeline(@"cache_kv");
        attend = pipeline(@"attend");
        add = pipeline(@"add_to");
        gateMul = pipeline(@"gate_mul");
        constexpr size_t batchBytes = kBatch * kHidden * sizeof(float);
        hidden = allocate(batchBytes);
        tmp = allocate(batchBytes);
        k = allocate(batchBytes);
        v = allocate(batchBytes);
        gate = allocate(batchBytes * 3);
        up = allocate(batchBytes * 3);
        post = tmp;
        q = gate;
        attended = up;
        kv = allocate(capacity * kLayers * 2 * kHidden * sizeof(uint16_t));
        logits = allocate(kVocabulary * sizeof(float));
        tokens = allocate(kBatch * sizeof(uint32_t));
    }

    Tokens predict(const Tokens &prompt) {
        size_t i = 0;
        while (i < prompt.size()) {
            size_t n = std::min<size_t>(kBatch, prompt.size() - i);
            forward(prompt.data() + i, n, i + n == prompt.size());
            i += n;
        }
        Tokens result;
        while (true) {
            const float *scores = static_cast<const float *>(logits.contents);
            auto best = std::max_element(scores, scores + kVocabulary);
            require(std::isfinite(*best));
            uint32_t token = best - scores;
            if (token == kEnd || token == kEndMessage)
                return result;
            require(token < kEnd && result.size() < kMaxTokens);
            result.push_back(token);
            forward(&token, 1, true);
        }
    }
};

int run(NSString *directory) {
    std::array<char, kRequestBytes + 1> input;
    size_t size = fread(input.data(), 1, input.size(), stdin);
    require(feof(stdin) && !ferror(stdin) && size > 0 && size <= kRequestBytes);
    auto data = [NSData dataWithBytes:input.data() length:size];
    NSDictionary *request = [NSJSONSerialization JSONObjectWithData:data options:0 error:nullptr];
    require([request isKindOfClass:NSDictionary.class]);
    NSString *text = request[@"text"], *language = request[@"language"];
    require([text isKindOfClass:NSString.class] &&
            [text lengthOfBytesUsingEncoding:NSUTF32LittleEndianStringEncoding] <=
                kTextScalars * sizeof(uint32_t) &&
            [text stringByTrimmingCharactersInSet:NSCharacterSet.whitespaceAndNewlineCharacterSet].length >
                0);
    require([language isKindOfClass:NSString.class]);
    bool zh = [language isEqualToString:@"zh"];
    require(zh || [language isEqualToString:@"en"]);
    require(![text containsString:@"<|"] && ![text containsString:@"<think>"] &&
            ![text containsString:@"</think>"]);
    require(NSProcessInfo.processInfo.thermalState < NSProcessInfoThermalStateSerious);
    auto model = std::async(std::launch::async, [directory] { return Model(directory); });
    Tokenizer tokenizer(directory);
    auto prompt = tokenizer.prompt(text, zh);
    Decoder decoder(model.get(), prompt.size());
    auto title = tokenizer.decode(decoder.predict(prompt));
    require(title.length > 0 && title.length <= 80 &&
            [title rangeOfCharacterFromSet:NSCharacterSet.controlCharacterSet].location == NSNotFound);
    NSData *json = [NSJSONSerialization dataWithJSONObject:@{@"title" : title} options:0 error:nullptr];
    require(json.length > 0 && fwrite(json.bytes, 1, json.length, stdout) == json.length);
    return 0;
}
}

int main(int argc, char **argv) {
    @autoreleasepool {
        try {
            if (argc == 3 && strcmp(argv[1], "--pack") == 0)
                return packTokenizer([NSString stringWithUTF8String:argv[2]]);
            if (argc != 2)
                return 1;
            return run([NSString stringWithUTF8String:argv[1]]);
        } catch (...) {
            return 1;
        }
    }
}
