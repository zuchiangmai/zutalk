# ZuTalk 多槽并行与弹性配额标准

> 本文定义 ZuTalk 客户端（`zutalk`）与城邦语音服务（`@pol/svc-zutalk`）的多槽并行标准、跨通道隔离不变量、服务端下发弹性并发协议及上游 Soniox 配额分级基线。凡涉及现场收音、外部素材导入、整场语音转写翻译与交城档案馆上传的改动，均须满足本标准与 `AGENTS.md` 十条原则。

## 1. 核心原则：按物理资源划分独立槽池

同一台设备上，只有**麦克风与系统内录硬件**是物理独占资源；外部音频解码、云端异步语音转写、多语翻译与城邦档案馆上传均针对各自独立的录音 `id` 目录工作，严禁共享单槽锁或串行单通道。

| 槽池 | 信号量 / 状态载体 | 物理瓶颈 | 并发槽位标准 | 入队容量标准 |
|---|---|---|---|---|
| **现场收音槽** | `Hub.recording` + `Outlet.session` | 麦克风/内录硬件、悬浮字幕窗、直播房间 | 固定 `1` 槽（点停止 `< 100 ms` 释放硬件，封盘退入后台，立即可开下一场） | `1`（录制中重复开麦回 `recording.under_way`） |
| **本地导入解码池** | `import_bg` | 本地 CPU（`symphonia` 解码 + `16 kHz` 重采样）与磁盘 `tape` 加密写 | `IMPORT_AT_ONCE_JOBS = 2`（流式每路内存 `< 4 MB`，保留磁盘 `fsync` 余量防现场掉块） | 单批 `IMPORT_BATCH_MAX_FILES = 64`（支持多选与任意页面拖拽直投） |
| **云端转写翻译池** | `refine_bg` | 上行带宽、Soniox Async API（`stt-async-v6`）、AI 翻译接口 | **按密钥来源弹性伸缩**：<br>• 自有密钥（`From::Own`）：`REFINE_OWN_SLOTS = 8`<br>• 城邦额度（`From::Granted`）：读取 `Quota` 下发的 `max_async_per_user`（默认 `5`，客户端钳制在 `1..=16`） | 全库待转写素材自动排队接力 |
| **档案馆上传池** | `file_bg` | 上行带宽、城邦 Zu 主机（`zu-recs` / `zu-blob`） | `FILE_AT_ONCE_JOBS = 4`（5 分钟分段流式读取每路 `9.6 MB`，与转写池完全解耦） | 全库待交城素材自动排队接力 |
| **标题话题池** | `title_bg` | AI 轻量 JSON 推理（`≤ 6,000` 字采样） | `TITLE_AT_ONCE_JOBS = 2` | 独立排队接力 |
| **本地迁移领回池** | `local_bg` | 本机磁盘批量重签（`0.8` 搬运与 `did:key` 领回） | `LOCAL_AT_ONCE_JOBS = 1` | 启动或登录时单次运行 |

## 2. 五条硬性并发不变量

1. **I-P1 现场零抢占（Live Non-Interference）**
   - `Command::Import` 严禁写入 `Hub.recording`、`Outlet.session`、`Outlet.frame`、`Outlet.level`、`Outlet.water` 或 `ViewEngine.active_recording`，严禁触发前端路由切页（保持用户当前所在的 `LivePage` / `LibraryPage` / `ReaderPage`）。
   - 导入与后台转写严禁调用 `Chain::begin_live` 或 `Chain::settle_live`，防止后台任务结束时误结算关闭正在进行的现场实时字幕租约。
   - `recording.rs` 中 `clear_water` 必须核对 `is_active(&session, &id)`，禁止上一场散场收尾抹除新开场次的水位线。

2. **I-P2 单素材因果序，跨素材零共享锁（Per-ID Causality）**
   - 互斥仅作用于**同一个 `id`**：`Hub::busy(id)` 为 `under_way(id) || importing.contains(id) || refining.contains(id)`。同一 `id` 在解码或转写完成前拒绝行编辑、销毁音频与提前交城；不同 `id` 之间完全并行。
   - 每个在途导入、转写、交城任务绑定独立的 `CancellationToken`；收到 `Command::Remove { id }` 时立即取消在途解码或网络轮询，并清理远端未决临时文件。

3. **I-P3 共享账本 `desk` 唯一单写（Single-Writer Metadata Commit）**
   - 按 `id` 物理隔离的大体积只追加文件（`tape/<id>/` 分钟块、`<id>/lines.jsonl` 的草稿 `take 0` 与新精修 `take n`）在各自受监督的 `Tree::blocking` 任务中并行写入。
   - 跨素材共享账本（`filings.jsonl`、`topics.jsonl`、SQLite `index.sqlite3`）以及可能与用户改标题、记笔记、改说话人并发的 `<id>/about.jsonl`，**唯一通过 `desk` 顺序作业提交**，从根源消除 `Pack::compact` 原子改名引起的并发覆盖丢记录。

4. **I-P4 定界多槽进度信号（Bounded `O(1)` Progress Signal）**
   - `Signal::Progress` 按槽池输出有界活跃切片（每池封顶 `PROGRESS_LANE_MAX_ITEMS = 16`）加 `queued_* : u32` 排队计数：
     ```rust
     pub const PROGRESS_LANE_MAX_ITEMS: usize = 16;

     pub struct Progress {
         pub imports: Vec<Writing>,
         pub refines: Vec<Writing>,
         pub files: Vec<Writing>,
         pub queued_imports: u32,
         pub queued_refines: u32,
         pub queued_files: u32,
         pub move_old: Option<Writing>,
         pub title: Option<Writing>,
     }
     ```
   - 序列化大小恒定有上界，严格通过 `i8_what_one_change_sends_does_not_grow_with_the_library`（5 条 vs 100 条录音状态比值 `1.00`）。

5. **I-P5 失败隔离与让槽退避（Fault Isolation & Permit Release）**
   - 单个槽位出错（如 `audio.file.codec`、`quota.daily`、`city.unreachable`）只更新该 `id` 的状态并发出对应稳定代码，不得中断同批导入或并行的其他槽。
   - 遇到可重试错误（`offline`、`server`、`busy`）进入 `supervise::again` 退避睡眠前，**必须先释放信号量许可**，把槽位让给队列中的其他任务。

## 3. 统一剩余时长池与零发版弹性并发标准

### 3.1 废除每日按批计次上限，统一归入剩余时长池

1. **单一用户心智（只看剩余时长）**：
   - 废除旧版迁移遗留的每日按请求计次拦截（`sonioxPerDay` / `aiPerDay`，原每翻译 40 行扣 1 次会误拦仍有充足时长的多槽导入用户）。
   - 客户端 `SettingsPage` 移除「出字 / AI 今日剩余次数」双进度条，仅保留清晰直观的**剩余可用时长**（由微美元余额 `left` 按当前声道数实时折算）。
2. **翻译与起标题同池计费闭环（防零余额刷接口）**：
   - 现场实时流（`live`）、整场/导入异步转写（`upload`）、多语翻译（`translate`）与 AI 起标题（`titles`）统一检查并扣减同一个月度基础 + 协调者专项授予（`talk/grant`）微美元时长池：
     - `translate`：调用前校验 `left > 0`；完成后按实际文本字符数折算微美元扣减（默认每 `1,000` 字符 `250 µ$`，最低 `50 µ$`，约合 5 秒实时字幕时长，占 1 小时录音总成本 `< 5%`）；
     - `titles`：调用前校验 `left > 0`；完成后每次固定扣减 `250 µ$`（约合 5 秒时长）。
   - 防刷由**同池真实扣费 + 单人并发槽上限（`maxAsyncPerUser` / `maxAiPerUser`）+ Nginx 速率限制（`20 r/s`）**三重兜底，无需每日次数墙。

### 3.2 服务端热更新弹性并发透传（`@pol/svc-zutalk` ↔ `zutalk`）

1. **服务端配置（`@pol/svc-zutalk`）**：
   - 新增热更新配置项（`field.volatile`）：
     - `maxAsyncPerUser`：单用户同时运行的 Soniox 异步转写槽数（范围 `1..32`，默认 `5`）；
     - `maxAiPerUser`：单用户同时运行的 AI 翻译/标题槽数（范围 `1..32`，默认 `5`）；
     - `aiMicrosPerKChars`：每千字符翻译折算微美元（范围 `0..10_000`，默认 `250`）；
     - `titleMicros`：单次起标题折算微美元（范围 `0..10_000`，默认 `250`）。
   - 放宽全城总池校验上限：`maxAsyncRunning` 与 `maxAiRunning` 配置范围从 `1..64` 扩展至 `1..500`，默认分别升至 `20` 与 `24`；`maxOpenLanes` 默认升至 `80`。
   - 城邦主机单人归档文件总容量 `DEFAULT_MAX_BLOB_TOTAL_BYTES`（`pol/packages/host/src/blobs.ts`）从 `5 GiB` 提升至 **`50 GiB`**（容纳约 440 小时未压缩 WAV 归档）。
2. **配额协议透传（`zutalk/quota`）**：
   - `quota` 返回体新增整数字段 `maxAsyncPerUser`（向后兼容旧客户端）。
   - 客户端收到 `QuotaUpdated` 后动态调整 `refine_bg` 城邦额度并发槽数（钳制在 `1..=CLIENT_MAX_REFINE_SLOTS (16)`）；自有密钥（`From::Own`）默认开 `8` 槽。
   - Soniox 异步状态轮询在两端统一改为**渐进轮询（`1.5 s → 3 s → 5 s` 封顶）**，将长音频轮询开销压至 `12 RPM/路`。

## 4. 三档容量配置基线与 Soniox 配额对齐

Soniox 控制台采用「单产品主指标联动缩放」（调高主并发指标会自动按比例放大文件暂存容量、文件数与 RPM），无需逐项单独申请子限额，且 ZuTalk 仅使用前两项语音识别能力（不使用 `Text-to-Speech` 与 `Custom voices`）。

### 4.1 Soniox 控制台高级限额实测基线与提额目标

| Soniox 产品与子限额（Advanced Limits） | 当前项目实测值 | `Async` 提至 `100` 后联动值 | 关键约束与架构对策 |
|---|---:|---:|---|
| **Real-time · Concurrent streams** | **`100`** | `100`（大会可升 `200`） | 日常 80 路实时字幕流（约 30–40 场多语同传）直接够用 |
| Real-time · Create temporary API key RPM | `400` | `400` | 单分钟可突发开场 130+ 场双语/三语录音 |
| **Async · Concurrent transcriptions**（主指标） | **`25`** | **`100`** | **唯一需要申请调高的主指标**（在组织级 `API quotas` 调高后下方子项自动联动放大） |
| Async · Number of pending transcriptions | `100` | `400` | Soniox 服务端自带 100 任务排队池 |
| Async · Total size / Total files | `10 GB` / `1,000` | `40 GB` / `4,000` | `upstreams.ts` 与 `ai/write.rs` 均已在 `finally` 立即 `DELETE` 文件与任务，不积压配额 |
| **Async · Requests per minute (RPM)** | **`500`** | **`2,000`** | **隐蔽瓶颈**：现行固定 `2 s` 轮询每路占 `30 RPM`，`17` 路并发即打爆 `500 RPM`；标准强制改用**渐进轮询（`1.5 s → 3 s → 5 s` 封顶，长任务降至 `12 RPM/路`）**，`20` 路并发仅耗 `~240 RPM` |
| Async · Files: Requests per minute | `500` | `2,000` | 独立于转写轮询计数（仅计上传与删除），完全充裕 |

### 4.2 城邦 `svc-zutalk` 三档热配置表（严格留出 20% 上游安全余量）

| 配置项 | 档位 A（适配当前 `100 / 25` 实测值，立即可开） | 档位 B（Async 提至 `100` 后日常档） | 档位 C（Real-time `200` / Async `200` 峰值档） |
|---|---:|---:|---:|
| `maxAsyncPerUser`（单人并发转写槽） | **`5`** | **`10`** | **`16`** |
| `maxAsyncRunning`（全城并发转写池） | **`20`**（留 5 路余量对齐 25） | **`80`** | **`160`** |
| `maxAiPerUser`（单人并发翻译槽） | **`5`** | **`10`** | **`16`** |
| `maxAiRunning`（全城并发翻译池） | **`24`** | **`64`** | **`128`** |
| `maxOpenLanes`（全城实时字幕总流数） | **`80`**（留 20 路余量对齐 100） | **`80`** | **`160`** |
| `sonioxPerDay` / `citySonioxPerDay` | `80` / `800` | `200` / `3,000` | `500` / `10,000` |
| `aiPerDay` / `cityAiPerDay` | `200` / `2,000` | `500` / `8,000` | `1,000` / `20,000` |

### 4.3 全链路其余四项配套限额基线

| 位置 | 限额项 | 现行值 / 状态 | 风险测算与调优标准 |
|---|---|---|---|
| **Soniox 控制台（外部）** | `Monthly budget`（月度硬上限） | 控制台顶部预算框 | 硬上限撞线会直接熔断全城识别；须留空或设为充足预算，仅靠邮件预警监控 |
| **AI 翻译服务商（外部）** | DeepSeek / OpenRouter / Bedrock RPM 与余额 | 取决于账号等级 | 20 份 1 小时音频转完后会突发约 `300` 批翻译请求；上游账号需具备 `≥ 60` 并发、`≥ 500 RPM` 及充足余额 |
| **城邦主机文件库（`pol`）** | `DEFAULT_MAX_BLOB_TOTAL_BYTES`（单 DID 总存储） | `5 GB`（`blobs.ts`） | 交城 WAV 每小时约 `115 MB`，单人传满约 `44` 小时即报 `city.full`；批量归档场景需将主机配额提至 `25–50 GB`（或后续切换压缩音频） |
| **城邦日常额度（`pol`）** | `aiPerDay` / `residentMonthlyMicros` | `60 次/天` / `$3.60/月` | 1 小时录音约需 `15` 批翻译，旧值导 `4` 场即耗尽当日次数；`aiPerDay` 须至少升至 `200`，高频记录员辅以 `talk/grant` 专项额度 |
| **Nginx 反代（已核验够用）** | `client_max_body_size` / `limit_req` | `110 MiB` / `20 r/s (burst 200)` | 远大于交城 5 分钟分段（`9.6 MB`）与 `zu-svc` `6 MB` 分块，无需改动 |

## 5. 界面交互与验证门禁标准

1. **全场景非阻塞导入**：
   - `Sidebar` 顶栏、`LibraryPage` 顶栏与 `HomePage` 底部均提供 `Import`（录音进行中保持可用），文件对话框开启 `multiple: true`。
   - 主窗口 `Shell` 全局支持拖拽音频文件直投，落点不跳转路由，侧栏实时插入新条目并显示 `Importing` → `Refining` 阶段。
2. **录制态跨页巡航与并行交城**：
   - 现场录音时可自由切往任意历史录音 `ReaderPage` 发起交城上传（`FileArchiveCard`），`Sidebar` 顶部与 `TopBar` 常驻实时计时胶囊一键回现场，`OutboundPage` 按条目独立渲染多条上传进度。
3. **自动化门禁**：
   - 必须包含四路并发集成测试：「1 场现场实时收音 + 3 份音频导入异步转写 + 2 条历史录音交城上传」在同一虚拟时钟下并行跑通，断言现场 `Water` 零 `Stalled`、`Session` 与实时租约不被后台任务干扰、`filings.jsonl` 与 `about.jsonl` 零记录丢失，且 `bash scripts/build/check.sh` 全部 16 道门禁全绿。
