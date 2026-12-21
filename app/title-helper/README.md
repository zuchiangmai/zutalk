# 本机标题推理

`zutalk-title` 面向 Apple Silicon 和 macOS 14 以上系统。使用系统 Foundation 和 Metal，编译只需 Xcode，不需要 Python、MLX 运行库或单独的 Metal 编译工具。着色器随可执行文件分发，首次使用时由系统编译。

## 构建与冒烟测试

在仓库根目录执行。将 `MODEL_DIR` 指向包含下列文件的模型目录。

```sh
bash app/title-helper/build.sh target/title-helper
# 新下载的原始模型只需执行一次。已安装的模型自带 tokenizer.bin。
if [ ! -f "$MODEL_DIR/tokenizer.bin" ]; then
  target/title-helper/zutalk-title --pack "$MODEL_DIR" > "$MODEL_DIR/tokenizer.bin"
fi
bash app/title-helper/tests/smoke.sh target/title-helper/zutalk-title "$MODEL_DIR"
bash app/title-helper/tests/benchmark.sh target/title-helper/zutalk-title "$MODEL_DIR" 30
```

测试需要本机 GPU。测试只使用合成文本，并检查空输入、未知语言、特殊标记、超长输入和文件缺失时程序是否拒绝并保持标准输出为空。

性能脚本轮换中文、英文和混合短稿。每轮新建进程，不清空系统文件缓存。用 macOS 的 `/usr/bin/time -l` 记录进程启动至退出的墙钟时间、CPU 时间和峰值物理内存。第一轮也计入中位数和 p95。结果不包括下载、索引取样、界面刷新、主应用内存和整机能耗。测安装版时可将第一个参数换为应用包内的 `Contents/Helpers/zutalk-title`。

## 接口与限制

安装阶段的 `--pack` 只读已校验的分词器并输出固定的 1,212,230 字节表。应用在临时目录内完成转换，再移除原始 JSON。普通推理只接收一个参数，即模型目录。调用方通过标准输入写入一份 JSON 后关闭管道。输入为 `{"language":"zh","text":"双语字幕的延迟如何降低？"}` 这样的短文本，语言支持 `zh` 和 `en`。最多读取 8192 字节，正文不超过 512 个 Unicode 标量，含指令最多 768 个 token。关闭思考，按最多 128 个 token 分块处理，贪心生成最多 26 个正文 token。仅在正常结束时输出一份 `{"title":"…"}` 并以 0 退出。输入或模型无效、计算失败、温度过高等情况均以非零状态退出。上层负责压力检查、超时取消、过滤无效候选和数据持久化。

程序只支持 [Qwen3-0.6B 4 位权重的固定修订](https://huggingface.co/mlx-community/Qwen3-0.6B-4bit/tree/73e3e38d981303bc594367cd910ea6eb48349da8)。推理时从本地读取 `config.json`、`tokenizer.bin`、`model.safetensors`，按实际加载到内存的数据校验长度和 SHA-256。分词器使用该修订的字节映射和合并顺序，推理内核固定采用 28 层、每 64 个权重一组的 4 位仿射量化和共享词嵌入。更新模型时须同步复查这些假设以及核心下载器中的校验值，并重新验证合成稿、峰值内存和冷启动时间。原生 Metal 计算的舍入可能改变输出，尤其在多个候选分数接近时。
