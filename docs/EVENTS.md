# 事件：读日志的词典

> 2026-11-21 起（P1-03 建，P1-25 按部件整理）。设计在 `docs/build/phases/P1.md` §3.13.1–§3.13.3。`scripts/build/rules/events.sh` 守着代码里的全部事件与本表一一对应；`core/tests/liveness.rs::every_event_in_the_catalogue_can_be_told_apart` 守着本表没有重复行且全部通过 `zutalk_log::is_code`。

ZuTalk 出了什么事，只看日志就要讲得出来。日志里只有**代码和数**：没有一句话、一个名字、一把钥匙。

## 怎么读一行

- **在哪里**：应用写 `<数据目录>/logs/zutalk.jsonl`（开发构建同时打到标准错误）；服务器写 `<ZUTALK_DATA>/logs/zutalk-server.jsonl` 并同时打到标准错误。
- **轮换**：单个文件到 8 MB 改名成 `zutalk.1.jsonl`，旧文件顺延，最多留 5 个，最旧的删掉；换完新文件第一行是 `log.turned`。重启接着往现有文件末尾写。
- **级别**：环境变量 `ZUTALK_LOG=debug` 开 `debug`，否则是 `info`。

一行一个平铺 JSON 对象，不嵌套：

```json
{"t_ms":1763712000123,"seq":4182,"level":"warn","component":"zutalk_core::rt::supervise","event":"part.state","part":"lane.0","from":"Running","to":"Waiting","why":"silent","wait_ms":250,"n":1}
```

每一行开头的五个字段：

| 字段 | 意思 |
|---|---|
| `t_ms` | 墙上时钟的毫秒 |
| `seq` | 本进程的第几行，从 1 起。中间缺号表示写线程队列满过并丢了行（见 `log.lost`）。写线程自己补的 `log.turned`、`log.lost` 不占号，`seq` 为 0 |
| `level` | `error`（会丢东西或中止）、`warn`（出岔子但自己恢复或拒绝单次请求）、`info`（状态转换、命令、活）、`debug`（每秒水位、每分钟清扫，默认不开） |
| `component` | 发它的 Rust 模块路径 |
| `event` | 稳定的事件代码，见下文事件表 |

其余是事件自己的字段，同名同义：

| 字段 | 意思 |
|---|---|
| `rec` | 录音的 id（开始时间十六进制加八位随机十六进制）。只有 `recording.*`、`session.status`、`refine.state`、`stall.snapshot` 带；其他事件靠时间归属（同一时刻至多一场录音） |
| `lane` | 第几条 lane（0 起；无 lane 的水位格为 `-1`） |
| `stage` | 水位表的哪一格（`Capture` / `Tape` / `Draft` / `Sent` / `Heard` / `Final` / `Frame` / `Shell` / `Screen`） |
| `part`、`task`、`tree`、`thread`、`queue`、`window` | 源码里写死的部件、任务、树、线程、队列名，或窗口标签 |
| `kind` | 命令、活、消息或统计的种类 |
| `code` | 结果：`ok`、`done` 或稳定的失败代码 |
| `why` | 原因代码；没有原因就是空串 `""` |
| `from`、`to` | 状态机转换前后的状态代码 |
| `n`、`job`、`snap` | 个数或第几次；活的递增序号（避开行头 `seq`）；停滞快照编号（0 表示非快照） |
| 带单位的数 | 以单位结尾：`_ms`、`_us`、`_bytes`、`_blocks`、`_lines`、`_samples` |

字段值出现 `"!"` 表示被运行时文法退回（不满足 `[A-Za-z0-9._:/-]` 或超过 64 字节，或字段名与行头冲突），次数记在 `zutalk_log::refused()` 和 `log.refused`。

## 哪些东西永远不在日志里

- 话里的任何一个词（原话与译文）、标题、说话人标签、笔记、搜索词；
- 钥匙、秘密、恢复密钥；
- DID（含本机身份的 `did:key`）、句柄、房间 id、链接、设备名、磁盘路径（`app.panic` 的源码路径除外）；
- panic 消息文本、服务器请求正文、签名者与查询串。

这由三层守住：编译期 `Plain` trait 只接受数、布尔、`&'static str` 与显式 `Id(..)`（`String` 和普通 `&str` 编不过）；运行期 `is_plain` 检查所有字符串；门禁的隐私测试（`nothing_said_or_secret_reaches_the_log` 与 `a_diagnosis_holds_nothing_that_was_said_and_no_secret`）验证落盘字节。P1 里经 `Id(..)` 进日志的只有录音 id、窗口标签与状态原因代码。

## 怎么读一组快照

当某一格刚变成 `Stalled` 或 `Dead` 时，看守用同一个递增的 `snap` 号（从 1 起，同一核心跨场不重号）连续写出一组平铺日志行。排查一次停滞只需按号拉出整组现场：

```sh
grep '"snap":1' <数据目录>/logs/zutalk.jsonl
```

同一 `snap` 号内依次是：

1. `stall.snapshot`：触发快照的录音 id、格、健康状态、原因与已不动毫秒数；
2. `water.mark`（每格一行）：此刻整份水位；
3. `stat.count` / `stat.peak` / `stat.spread` / `stat.queue`：此刻整份统计与各队列深度；
4. `task.running`：根树上此刻正在运行的所有任务与阻塞调用及其已运行毫秒数；
5. `stall.snapshot.end`：本组总行数 `lines`（含头尾），用于核对未丢行。

同一场录音里同一格、同一个原因只留一组快照，长停滞不会灌满日志。

## 自检包里有什么

发 `Command::Diagnose` 后，desk 在 `<数据目录>/diagnose/<毫秒时间戳>/` 下原子写入一个 `ZuTalk-YYYYMMDD-HHMMSS-sssZ.zip`。文件名用 UTC，界面按本机时间显示。最多保留最近 3 份，另存的副本由用户管理。旧版散文件夹不自动转包。只将最近一次导出的文件名、大小、统计摘要和最近事件预览交给界面，文件拖放、复制和另存均由桌面端处理。

- `timeline.json` 的 `entries` 按毫秒时间戳 `t_ms`、日志序号 `seq`、读取顺序升序排列。`utc` 便于直接阅读。仅收录应用启动、录音起止、字幕连接和缺口、精修状态及日志丢失。最多收录最近 512 条相关事件，`omitted` 说明更早的相关事件有多少条未收入时间线。`incomplete` 单独标记原始日志是否缺失。两者互不替代。
- `report.json` 记录导出时间 `created_ms`、有效日志文件数 `log_files`、有效事件数 `events`、跳过行数 `skipped` 和不完整标记 `incomplete`。首末事件时间 `first_ms`、`last_ms` 是实际观察到的范围，不能保证中间全程有日志。没有可用行时二者为 `null`。
- `report.json` 的 `timeline` 给出收录数 `included`、省略数 `omitted` 和最近 6 条异常或恢复记录 `recent`。界面按本地时间显示，不带录音 ID。旧版 ZIP 缺少此字段时仍能恢复文件卡片。
- `link_changes` 统计全部 `lane.link`，包括恢复连接。`caption_gaps` 统计 `lane.gap`，`refine_failures` 只统计 `refine.state` 进入 `Failed`。`latest` 中的 `link_warning`、`caption_gap`、`refine_failure` 各取时间最近一条的 `t_ms` 和 `why`，未观察到事件或缺少原因时对应值为 `null`。

- `about.json`：版本、系统、架构、日志级别、进程已运行毫秒数（`up_ms`）、谁在签（`who`：`nobody` / `local` / `person`）、下一场设置中的代码项（`spoken`、`shown`、`sound`、`captions`）以及各服务钥匙来源（`keys`）；
- `water.json`：此刻整份水位（每格位置与健康判断）；
- `stats.json`：此刻整份统计（计数、高水位、延迟分布、每条队列容量/深度/最深/满/丢弃）；
- `tasks.json`：此刻核心根树上正在运行的全部任务和阻塞调用（含 `for_ms`）；
- `logs/` 只收当前的 `zutalk.jsonl` 和上一份 `zutalk.1.jsonl`，每份最多读 8 MiB。逐行校验并重新编码通过检查的字段。刷新失败、文件读取异常、超长、残行、格式错误或 `log.lost` 都会标记为不完整。包内没有音频、对话文字或密钥。

### 读故障时间线

先核对 `report.json` 的日志范围和完整性，再看 `timeline.json`。同一通道发生异常后回到 `Live` 才标为 `Restored`，首次连接和 `Stopped(done)` 正常收尾只作为上下文。文件中的通道号 `lane` 从 0 开始，界面从 1 开始。录音切换会清空通道关联。应用重启、日志丢失或跳过损坏行后重新建立关联。只有同一条录音的精修先失败再完成，预览才显示精修恢复。

`lane.gap` 的 `t0_ms`、`t1_ms` 是录音内的相对位置，二者之差表示字幕缺口长度。`t_ms` 是事件写入的时间。相邻事件只说明先后顺序，不能据此认定断线导致精修失败。用 `why` 查看原因码，`lane.open` 与 `recording.end` 的 `code` 也归入 `why`。如需核对原始行，结合 `event`、`t_ms` 和 `seq` 查找 `logs/`。

排查卡顿时，先看 `about.json` 确认运行环境，再看 `water.json` 哪一格非 `Live`，对照 `stats.json` 队列深度与 `tasks.json` 卡住的阻塞调用，最后在 `logs/` 里搜那一格的 `judge.verdict` 和对应 `snap` 号的快照。

## 事件

### 启动与日志

| 事件 | 级别 | 谁在什么时候发 | 字段 |
|---|---|---|---|
| `app.start` | info | 外壳装好日志后写出的第一行，记下运行环境与级别 | `version` `os` `arch` `level` |
| `app.active` | info | 开启遥测时每个 UTC 日首次运行写出的每日活跃心跳 | `day`（UTC 日序号） |
| `app.unclean_exit` | warn | 开启遥测时重启发现上次未正常退出，完成崩溃日志尾部补报后发出 | `version`（上次运行版本） `panicked`（是否含 panic） `events`（补报条数） |
| `app.instance` | warn | 另一个实例已持有 `<data>/zutalk.lock`，或无法打开单实例锁文件 | `code`（`busy` / `error`） |
| `app.exit` | warn | 退出排空看门狗超时，强制结束进程以防卡死关机或更新 | `code`（`timeout`） `budget_ms` |
| `app.panic` | error | 进程 panic 钩子在任何线程 panic 时发出（不带消息文本），随后刷盘 | `thread`（无名时为 `unnamed`） `file`（工作区外仅留末两段） `line` |
| `log.turned` | info | 日志写线程轮换文件后在新文件第一行写出（`seq = 0`） | `files`（当前保留文件数） |
| `log.lost` | warn | 日志写线程发现上一行之后日志队列满过，在下一行前补写（`seq = 0`） | `n`（这段丢掉的行数） |

### 队列、树与监督

| 事件 | 级别 | 谁在什么时候发 | 字段 |
|---|---|---|---|
| `queue.full` | warn | 有名字的队列首次从「有位」变成「满」时发一次（边沿触发） | `queue`（P1 全部 14 个：`capture.pump`、`capture.ended`、`capture.file`、`audio`、`tape`、`lane.events`、`draft`、`hub.mail`、`desk`、`write.wav`、`city.audio`、`shell.joins`、`shell.updates`、`shell.power`） `policy`（`wait` / `drop` / `reject` / `end`） `capacity` |
| `queue.clear` | info | 满过的队列重新成功放进元素（或广播读者追上）时发出 | `queue`（同上） `lost`（这段满期间退回或丢弃的个数） |
| `task.start` | info | `Tree::spawn` 或 `Tree::keep` 在某棵树上起一个任务时发出 | `tree` `task` |
| `task.end` | info；panic 时 error | 树上一个任务正常结束、被取消或 panic 被接住时发出 | `tree` `task` `code`（`done` / `cancelled` / `panic`） `ran_ms` |
| `task.refused` | warn | 往已经开始收尾（`wait`）的树上尝试起新任务时发出 | `tree` `task` |
| `thread.start` | info | `rt::supervise::thread` 起的具名操作系统线程启动时发出 | `thread` |
| `thread.end` | info；panic 时 error | 具名操作系统线程退出或 panic 被接住时发出 | `thread` `code`（`done` / `panic`） `ran_ms` |
| `part.state` | info；`to = "Waiting"` 时 warn | 受监督部件（`Watch` 状态机）每次状态转换时发出 | `part`（P1 全部 7 个：`tape`、`draft`、`lane.0`、`lane.1`、`lane.2`、`frame`、`shell.pump`） `from` `to`（`Opening` / `Running` / `Waiting` / `Ended`） `why` `wait_ms` `n` |
| `part.gave_up` | error | 受监督部件撞到重启上限（1 分钟 8 次或 120 秒无健康运行）放弃自愈时发出 | `part`（同上） `why` `n` |
| `keep.lost` | warn | 落盘部件（`rt::keep`）在写一批数据时失败或 panic，丢掉这一批并准备重开 | `part`（`tape` / `draft`） `n`（本批条数或块数） `why`（错误代码或 `panic`） |

### 统计与汇总

| 事件 | 级别 | 谁在什么时候发 | 字段 |
|---|---|---|---|
| `stats.summary` | info | `stats` 任务每分钟发出一次，随后紧跟这一分钟内动过的 `stat.*` 行 | `snap`（0） `up_ms` `rows`（随后行数） |
| `stat.count` | info | 每分钟汇总（`snap = 0`）或停滞快照（`snap > 0`）里的一条计数行 | `snap` `name` `n` |
| `stat.peak` | info | 每分钟汇总或停滞快照里的一条高水位行 | `snap` `name` `now` `most` |
| `stat.spread` | info | 每分钟汇总或停滞快照里的一条分桶延迟分布行 | `snap` `name` `n` `p50` `p99` `most` |
| `stat.queue` | info | 每分钟汇总或停滞快照里的一条队列状态行 | `snap` `name` `capacity` `depth` `deepest` `sent` `full` `lost` |
| `stats.full` | warn | 某类统计行数到达上限或名字超过 32 字节时发一次（每类一次） | `kind`（`counts` / `peaks` / `spreads` / `queues` / `tasks`） |

### 身份与核心（hub / work）

| 事件 | 级别 | 谁在什么时候发 | 字段 |
|---|---|---|---|
| `hub.boot` | info | hub 的启动与安装状态机 `Boot` 转换时发出 | `from` `to`（`Starting` / `Ready` / `Installing`） `why`（`boot` / `update` / `update.install`） |
| `boot.step` | info；失败时 warn | 启动流程里每一步做完时发出（`devices` 另带设备个数，不含设备名） | `step`（P1 全部 4 个：`settings`、`identity`、`invites`、`devices`） `code` `ms`（`devices` 另带 `n`） |
| `identity.who` | info；`to = "nobody"` 时 warn | 启动、登录或登出切换签名身份时发出；非首次启动而 `made = true` 表示秘密曾丢失 | `from` `to`（`nobody` / `local` / `person`） `why`（`boot` / `sign_in` / `sign_out`） `made` |
| `identity.auth` | info；失败时 warn | 身份登录/建号/恢复状态机 `AuthFlow` 每次状态转换时发出 | `from` `to`（`Idle` / `Scanning` / `Confirm` / `Creating` / `Recovering`） `why` |
| `identity.adopt` | info；失败时 warn | 首次登录或进行中本机录音封盘后，把本机 `did:key` 记录与词表重签领回本人书架时发出 | `recordings` `terms` `code`（`ok` 或失败码） |
| `identity.discard_local` | info；失败时 warn | 用户显式清理本机 `did:key` 备份书架与本机索引时发出 | `code`（`ok` 或失败码） |
| `quota.updated` | info；失败时 warn | 向服务器拉取或刷新按服务每日额度结束时发出 | `soniox_left` `openrouter_left` `code`（`ok` 或失败码） |
| `command.done` | info；被拒绝时 warn | hub 同步处理完一条界面命令时发出（带 IO 的命令随后看 `job.done`） | `kind`（`Command` 变体名） `code`（`ok` 或拒绝码） `took_us` |
| `command.refused` | warn | `Core::send` 遇到 hub 邮箱满或已关闭，命令未能入队时发出 | `kind` `code`（`busy`） |
| `hub.turn.slow` | warn | hub 单次消息处理超过预算 `HUB_TURN_BUDGET_US`（1000 µs）时发出 | `kind` `took_us` |
| `report.unavailable` | warn | 出错统计或遥测批次发送失败，已按退避或丢弃策略处理 | 无 |
| `telemetry.reset` | info | 用户在设置中重置随机安装编号，清掉本地旧编号并生成新编号后发出 | 无 |
| `feedback.sent` | info；失败时 warn | 一键反馈提交结束时发出（绝不含说明正文、回执码或安装编号） | `code`（`ok` 或失败码） `bundle`（是否附带诊断包） |
| `notice.said` | info | 核心通过 `Voice::say` 或 `Voice::say_about` 向界面发出一条稳定提示代码时发出 | `code` `rec`（只在提示关于某一场录音时有，如交城的结果） |
| `file.cancel` | info | 用户用 `Command::CancelFile` 停下一场录音的交城时发出；结果随后看 `job.done(kind = "file")` 与 `notice.said` | `rec` `queued`（`true` 表示还在排队、尚未开始传） |
| `file.hurry` | info | 用户用 `Command::RetryFile` 结束交城的退避等待、要求马上再试时发出 | `rec` |
| `job.start` | info | `desk` 或 `Work` 的一件异步/阻塞活开始执行时发出 | `kind`（`boot`、`settings`、`sign`、`confirm_signin`、`signout`、`discard_local`、`signin`、`create`、`recover`、`quota`、`profile`、`claim`、`clip`、`rotation_saved`、`calendar`、`install`、`refresh`、`change`、`note`、`refine.prepare`、`remove`、`restore`、`term`、`topic.save`、`topic.remove`、`topic.import`、`topic.remember`、`title.pick`、`titles`、`destroy`、`export`、`export.write`、`export.audio`、`host.make`、`host.slot`、`host.gone`、`host.recover`、`file.begin`、`file`、`import.open`、`import`、`write.commit`、`own_key`、`diagnose`、`feedback.prepare`、`index.sync`、`sweep`、`write`、`move`） `job`（递增序号） `waited_ms` |
| `job.done` | info；`code != "ok"` 时 warn | `desk` 或 `Work` 的一件活结束时发出 | `kind`（同上） `job` `code`（`ok` / `stale` / `cancelled` / `panic` 或失败码） `ms` |
| `job.again` | warn | 后台或重试任务（`write`、`file`、`create`、`claim`）遇可恢复失败，退避等待下一次重试时发出 | `kind` `why` `wait_ms` `n` |
| `import.start` | info | 后台文件导入池开始解码一条音频文件时发出 | `rec` |
| `import.done` | info；失败时 warn | 后台文件导入结束（封盘完成、取消或失败并清理）时发出 | `rec` `code`（`done` / `cancelled` 或失败码） `blocks` `ms` |
| `topic.saved` | info；失败时 warn | 保存、删除、从文件提取、记词入主题或迁移旧词表到 `talk/topic` 完成时发出 | `op`（`save` / `remove` / `import` / `remember` / `migrate`） `pinned` `terms` `code` |
| `topic.context` | info | 现场开录或整场精修起动前装配固定与选中主题上下文时发出（只记数量与字符数，不含内容） | `rec` `where`（`live` / `refine`） `topics` `terms` `pairs` `text_chars` |
| `titles.model` | warn | 本地模型检查、下载、移除或切换自动命名失败 | `code` |
| `titles.done` | info | 本机生成标题与话题完成、跳过、取消或失败。没有标题、话题和原文 | `rec` `code` `applied` `tags` `ms` |
| `host.state` | info；失败退回 `Idle` 时 warn | 主持状态机 `HostState` 切换或对外开关变化时发出 | `from` `to`（`Idle` / `Arming` / `Armed` / `Live` / `Stopping`） `why` `outbound` `viewers` |
| `host.room` | info；失败时 warn | 向服务器发送 `make`、`slot` 或 `gone` 请求结束时发出（不含房间 id 或密钥） | `action`（`make` / `slot` / `gone`） `code` `viewers` `ms` |
| `host.recover` | info；失败时 warn | 启动或登录发现遗留 `host.lock` 后自动发 `gone` 清理结束时发出 | `code`（`ok` / `gone` 或失败码） |
| `venue.captions` | warn | 更换语音密钥时驻场字幕重启命令未能入队 | `code` |
| `venue.phase` | info | 驻场模式阶段 `VenuePhase` 发生转换（含静默窗、闭门断麦与收音启停）时发出 | `from` `to`（`Off` / `Quiet` / `Paused` / `Armed` / `Capturing`） `mic` |
| `venue.reel` | info；缓冲池满时 warn | 驻场加密暂存的 Ogg 音卷新建、5 分钟封片、封卷或崩溃恢复时发出（不含场地名或路径） | `op`（`open` / `part` / `seal` / `recover` / `full` / `retry` / `failed`） `why` `parts` `ms` |
| `venue.upload` | info；失败时 warn | 驻场后台上传任务向城邦主机递交 `tape/reel` 或已校验的 Ogg 分片结束时发出 | `code`（`ok` 或失败码） `parts` `bytes` `ms` |
| `refine.state` | info；到 `Failed` 时 warn | 整场精修状态机 `RefineStatus` 切换时发出（`Draft` / `Refining` / `Refined` / `Failed`） | `rec` `from` `to` `why` `take` |
| `tape.recover` | warn | 未封口录音自动恢复次数超过上限，跳过继续自动重试以防崩溃循环 | `rec` `code`（`exhausted`） `attempts` |
| `migrate.helper.done` | info；失败时 warn | 一跳升级遇 0.8.5/0.8.6 未交接旧库时，后台调用随包内置 `zutalk-handover-08` 写出 `handover/` 结束时发出（绝不含路径或录音信息） | `code`（`ok` / `migrate.missing`） `exit`（仅失败时，子进程退出码） |
| `migrate.repoint` | info；读写旧库失败时 warn | 0.8 旧库里仍记在改名前文件夹（Zulangue）下的音频块，被改指到 `ZuTalk/audio/` 下真实所在位置时发出；改指后会让 `zutalk-handover-08` 重新交接一次，补上曾因「音频不在数据文件夹」被跳过的录音（绝不含路径或录音信息） | `code`（`ok` / `migrate.db`） `rows`（改指的音频块数，仅 `ok`） |
| `migrate.done` | info；有跳过项或失败时 warn | 0.8 资料库后台搬运任务（`job.move`）结束时发出（绝不含录音标题、id、路径或 DID） | `moved`（本次新搬入条数） `already`（书架已存在含墓碑条数） `skipped`（失败跳过条数） `code`（`ok` 或失败码） `ms` |
| `diagnose.wrote` | info | `desk` 原子写完一份自检包并清理超额旧包后发出 | `files`（包内文件总数） `bytes`（ZIP 文件字节数） |

### 投影索引与查询（view）

| 事件 | 级别 | 谁在什么时候发 | 字段 |
|---|---|---|---|
| `index.open` | info；`why = "corrupt"` 时 warn | 打开或重建本机 SQLite 投影索引完成时发出 | `mode`（`existing` / `rebuilt`） `why`（`ok` / `missing` / `version` / `owner` / `corrupt`） `rows` `ms` |
| `index.sync` | debug；失败时 warn | 写事实后增量同步 SQLite 索引的一步完成时发出 | `op`（`upsert` / `remove` / `audio` / `filing` / `refine`） `code` `ms` |
| `query.done` | info；非 `ok` 时 warn | L3 `ViewEngine` 完成或取消一次视图查询时发出 | `view` `code`（`ok` / `cancelled` / `starting` / 失败码） `ms` `rows` |
| `overview.failed` | warn | 录后概览无法在本地读取音频，仍保留原文覆盖 | `code`（`keys.store` / `audio.file.open` / `panic`），不记原文和音频 |
| `query.slow` | warn | L3 视图查询耗时超过 `QUERY_BUDGET_MS`（100 ms）时发出 | `view` `ms` |
| `view.invalidate` | debug | 视图版本号递增并推入失效通知时发出 | `view` `version` |

### 采集与落盘

| 事件 | 级别 | 谁在什么时候发 | 字段 |
|---|---|---|---|
| `capture.source.open` | info | 采集声源线程成功打开一个音频输入设备时发出 | `source`（声源序号，0 起） `ms` |
| `capture.source.broke` | warn | 某个音频声源中断，准备退避后重开时发出 | `source` `why` `wait_ms` |
| `capture.source.chosen` | info | 录音进行中用户改选了麦克风，该声源线程发现后立即去开新设备时发出（不退避、不计入 `capture.reopens`、不发「已重连」提示；旧设备保持打开，直到新设备的音频送达采集泵） | `source` |
| `capture.source.ended` | error | 某个音频声源遇到不可恢复错误（如无权限），放弃该声源时发出 | `source` `why` |
| `capture.pad` | warn | 时钟策略（`wall_clock_policy`）决定补静音以对齐墙上时钟时发出 | `ms`（补的静音毫秒数） |
| `capture.end` | error | 时钟策略判定落后超限（如合盖睡眠 > 60 秒）而主动结束采集时发出 | `why`（`asleep`） |
| `capture.pause` | info | 采集泵收到并应用暂停或继续指令时发出 | `paused` |
| `capture.ring.lost` | warn | 采集泵在周期读取中发现某声源无锁环丢过回调样本时发出 | `source` `samples` |
| `tape.pad` | warn | `tape::Writer` 收到靠后的音频块，把中间丢失的洞补成加密静音块时发出 | `from_ms` `blocks` |
| `draft.gap` | warn | 草稿队列满过又恢复后，写入一行 `…` 空缺标记覆盖丢失区间时发出 | `t0_ms` `t1_ms` `lines`（丢失行数） |

### 录音、字幕与水位看守

| 事件 | 级别 | 谁在什么时候发 | 字段 |
|---|---|---|---|
| `recording.start` | info | 一场录音建立并开始采集时发出 | `rec` `source`（`mic` / `system` / `both` / `file`） `lanes` `columns` `captions`（`live` / `file` / `captions.off` / `captions.no_key`） |
| `recording.first_word` | info | 一场录音首次收到非空字幕词（定稿或草稿尾行）时发出一次，同时记入 `caption.start_ms` 与 `caption.first_ms` 延迟分布 | `rec` `start_ms`（从点击开始到首字毫秒数） `first_ms`（从首块音频到首字毫秒数） |
| `recording.phase` | info；到 `Ended` 带失败代码时 error | 录音生命周期状态机 `Phase` 每次切换时发出（含上一阶段耗时） | `rec` `from` `to`（`Opening` / `Recording` / `Paused` / `Closing.Capture` / `Closing.Tape` / `Closing.Lanes` / `Closing.Frame` / `Closing.Draft` / `Sealing` / `Ended`） `why` `ms` |
| `recording.mic` | info | 录音进行中设置里的麦克风变了、且声音来源结构与本场开始时相同，录音任务把新选择交给采集时发出 | `rec` `named`（`true` 指定了设备，`false` 跟随系统默认） `taken`（采集是否有可改选的麦克风声源） |
| `recording.end` | info；带失败代码时 error | 一场录音彻底收尾（封好 tape 并落盘）后发出 | `rec` `code`（`done` 或结束原因码） `ms` |
| `session.status` | info | 面向界面的录音状态句 `Status` 发生变化时发出 | `rec` `from` `to`（`Recording` / `Paused` / `AudioOnly` / `Connecting` / `Behind`） `why` |
| `lane.open` | info；失败时 warn | 一条字幕 lane 每次尝试取钥匙并拨号连接服务后发出（成败都发） | `lane` `code`（`ok` 或失败码） `keys_ms` `dial_ms`（未到拨号为 0） |
| `lane.link` | info；到 `Behind` 或非 `done` 的 `Stopped` 时 warn | 一条 lane 自身连接状态 `Link` 变化时发出 | `lane` `from` `to`（`Connecting` / `Live` / `Behind` / `Stopped`） `why` |
| `lane.gap` | warn | 一条 lane 跳边、断连或崩过重连后向帧任务和草稿报告丢失区间时发出 | `lane` `t0_ms` `t1_ms` `why` |
| `lane.kick` | warn | 看守发现 `Heard` 停滞（服务收音不回话），踢掉该 lane 迫使其重连时发出 | `lane` `why`（`silent`） |
| `lane.reconnect` | info | 收到 `Command::Reconnect` 后把已放弃（`Dead`）的 lane 重新拉起时发出 | `lane` |
| `frame.fit` | info | 组帧器 `fit` 为把单帧压进 8192 字节而让掉的层级 `Fit` 发生变化时发出 | `from` `to`（`Whole` / `Lines` / `Units` / `Tail`） `bytes` |
| `water.mark` | debug；在快照里是 warn | 看守每秒采样写出的各格水位（`snap = 0`），或停滞快照里的各格水位（`snap > 0`） | `snap` `stage` `lane`（无 lane 为 `-1`） `at` `moved_ms` `why` `ended` |
| `judge.verdict` | 到 `Live` info；`Slow` / `Stalled` warn；`Dead` error | 看守判定某一格的健康状态 `Health` 发生变化时发出 | `stage` `lane` `from` `to` `why` `action`（`none` / `reopen` / `tell` / `end`） |
| `stall.snapshot` | `Stalled` warn；`Dead` error | 某一格刚变成停滞或停了时写出的快照头 | `snap` `rec` `stage` `lane` `health` `why` `idle_ms` |
| `stall.snapshot.end` | `Stalled` warn；`Dead` error | 一组停滞快照的尾行，记录总行数以防截断 | `snap` `lines` |
| `task.running` | warn | 停滞快照里列出的根树当前运行任务或阻塞调用（每个一行） | `snap` `tree` `task` `kind`（`task` / `kept` / `blocking`） `for_ms` |

### 外壳与界面

| 事件 | 级别 | 谁在什么时候发 | 字段 |
|---|---|---|---|
| `shell.power` | warn | Windows 防休眠请求或释放失败 | `code` |
| `shell.join` | info | 一个窗口向外壳推送任务 `shell.pump` 订阅事件通道时发出 | `window` `replaced`（是否顶掉了该窗口旧通道） |
| `shell.sink.gone` | warn | 某个窗口的通道已关闭或发送时 panic，被推送任务移出订阅表时发出 | `window` `why`（`closed` / `panic`） |
| `shell.captions` | info；失败时 warn | 外壳按 `State.captions` 变化向字幕窗投递显隐请求后发出 | `shown` `code`（`ok` / `missing` / `failed`） |
| `shell.captions.native` | info；异常时 warn | macOS 原生字幕初始化、投影屏断开或本机窗口操作失败 | `code`（`ready` / `disconnected` / `failed`） |
| `shell.captions.style` | info；失败时 warn | 外壳按当前字幕场合变化向字幕窗投递置顶、穿透点击、全屏或几何变更后发出 | `scene`（`self` / `band` / `stage` / `facing`） `top` `pass` `full` `code`（`ok` / `missing` / `failed`） |
| `shell.main_thread.stalled` | warn | 外壳主线程心跳超过 `BEAT_STALLED_MS`（2000 ms）未回时发出（每次停滞仅一条） | `waited_ms` |
| `shell.main_thread.back` | info | 停滞的主线程终于执行完那次心跳回调时发出 | `stalled_ms` |
| `ui.frame.gap` | warn | 界面每秒回报中 `gaps > 0`（两次 rAF 间隔超 250 ms）时外壳写出 | `window` `gap_ms` `n` |
| `update.channel` | warn | 读取更新渠道失败，使用正式版 | `code`（`read`） |
| `update.exit` | info；出错时 warn | 退出时更新已推迟、失败或退出任务已关闭 | `code`（`deferred` / `failed` / `closed`） |
| `update.cache` | info；出错时 warn | 已验证缓存命中、写入失败或清理失败 | `code`（`hit` / `write` / `clear`） |
| `update.progress` | warn | 主窗口未收到下载进度 | `code`（`emit`） |
| `update.look` | info；出错时 warn | 外壳 `updates` 任务查了一次新版本后发出 | `code`（`none` / `ready` / `update`） |

### 服务器

| 事件 | 级别 | 谁在什么时候发 | 字段 |
|---|---|---|---|
| `server.start` | info | 服务器装好日志后写出的第一行 | `version` |
| `client.errors` | info | 版本、系统、架构、预定义错误码及计数。服务端接收匿名汇总，不含身份及原始日志 | `version` `os` `arch` `code` `count` |
| `server.request` | info；状态 ≥ 500 时 warn | 服务器答完一个 HTTP 请求时由中间件发出（不带路径参数与正文） | `route`（`ROUTES` 表代码，未命中为 `none`） `status` `ms` |
| `server.sweep` | debug | 服务器执行一次过期房间清扫后发出 | `ms` `removed` |
| `server.cities` | info | 服务器启动时读完 `ZUTALK_CITIES` 后发出 | `cities`（所服务城的个数） |
| `grant.admit` | info | 收下一条额度时发出 | `via`（`list`：在过渡名单上；`city`：按城的治理链在任） |
| `grant.refuse` | info | 额度验签通过、但签名者不被认时发出 | `code`（`coordinator` / `city` / `city-doc` / `city-host` / `directory`） |
| `city.fetch` | info；失败时 warn | 服务器取完一座城的治理链（在受监督任务 `city.fetch` 里）后发出 | 成功：`code`=`ok` `records` `invitations` `discarded`（验签不过而丢掉的） `verified`（这次新验的） `terms` `ms`；失败：`code` `ms` |
| `city.fork` | warn | 取到的治理链有分叉（两条记录列同一条为前一条，主机出错）时发出 | `forks` |
| `server.watch` | info | 服务器启动时读完监控、告警与来源头配置后发出 | `pages` `bot` `header` |
| `telemetry.batch` | info | 服务器收下并入库一批客户端遥测事件后发出（不含安装编号与地址） | `events` `added` `dropped` `fresh` |
| `telemetry.full` | warn | 服务器当日遥测总条数达到上限，拒绝后续批次时发出 | `events` |
| `telemetry.forget` | info | 服务器响应安装删除请求并清除其名下事件后发出 | `events` |
| `telemetry.sweep` | info | 监控任务清理到期原始事件、不活跃安装、旧日汇总与到期反馈后发出 | `events` `installs` `daily` `feedback` |
| `telemetry.watch` | warn | 监控任务轮询汇总、清理或告警失败时发出 | `code` |
| `feedback.kept` | info | 服务器收下一份用户反馈及可选诊断包后发出（不含说明正文、回执码与安装编号） | `note_bytes` `bundle_bytes` `numbered` |
| `alert.raised` | info | 告警规则触发一条新崩溃、错误突增、上报中断或日报时发出 | `rule`（`crash` / `spike` / `silent` / `digest`） `sent` |
| `alert.dropped` | warn | 每小时告警条数达到上限，丢弃后续告警时发出 | `rule` |
| `alert.unsent` | warn | 向通知机器人投递告警失败时发出（只记状态码，不记带密钥的地址） | `rule` `status` |
| `ops.refused` | warn | 监控页同一来源每分钟输错口令次数超限时发出 | `code`（`busy`） |

## 出了事先看什么

| 症状 | 先搜哪些事件 | 怎么往下追 |
|---|---|---|
| **字幕停了** | 先看 `recording.start` 的 `captions`；再搜 `judge.verdict`、`part.gave_up`、`lane.open` | 若 `captions != "live"`，本场本来就不开字幕（如 `captions.no_key`）。否则看 `judge.verdict`：`Heard` 到 `Stalled(silent)` 会伴随 `lane.kick` 与重连；`Sent` 到 `Stalled`/`Dead` 看前面 `lane.open` 的 `code`（`connect` / `keys` / 服务错误）及 `keys_ms`、`dial_ms`，再用同一 `snap` 号拉出 `stall.snapshot` 看全部水位和队列 |
| **录音自己结束了** | 先搜 `recording.end`（级别 `error`）和紧挨其前的 `recording.phase` | 看 `recording.end` 的 `code`：`audio.stalled` 向上追 `judge.verdict(Capture)` 和 `capture.source.*`；`asleep` 追 `capture.end`；`tape` 追 `queue.full(queue = "tape")` 与 `keep.lost`、`part.state(part = "tape")`；若停在收尾卡住，看最后一条 `recording.phase` 的 `to`（停在哪一步 `Closing.*`） |
| **界面卡了** | 先搜 `shell.main_thread.stalled`、`ui.frame.gap`、`judge.verdict`（`Shell` / `Screen`） | 有 `shell.main_thread.stalled` 说明外壳主线程被系统或回调堵住，等 `shell.main_thread.back` 看持续多久；有 `ui.frame.gap` 说明前端渲染掉帧（看 `window`、`gap_ms`、`n`）；`Shell` 停滞则追 `shell.join`、`shell.sink.gone`、`part.state(part = "shell.pump")` |
| **命令没反应** | 先搜 `command.refused`、`command.done`、`hub.turn.slow`、`job.start`、`job.done` | 有 `command.refused(busy)` 看 `queue.full(hub.mail)`；有 `command.done` 且 `code != "ok"`（如 `starting`、`sign_in.first`、`busy`）直接读 `code`；`command.done(ok)` 后没结果，对照同 `kind` 的 `job.start` 有没有配对的 `job.done`，没有则说明卡在阻塞活或网络里（看自检包 `tasks.json` 或快照里的 `task.running`） |
| **索引损坏或重建** | 先搜 `index.open`、`index.sync`、`stat.count(name = "index.rebuilds")` | 看 `index.open` 的 `mode` 与 `why`：`missing` / `version` / `owner` 属正常重建，`corrupt` 表示原 SQLite 库损坏并已从 `Shelf` 自动流式重建（看 `rows` 与 `ms`）；若平时写后列表不更新，搜 `index.sync` 看 `op` 与 `code != "ok"` 或对账 `job.done(kind = "index.sync")` |
| **慢查询或被取消** | 先搜 `query.slow`、`query.done`、`view.invalidate`（开 `debug`） | 有 `query.slow` 直接看是哪种 `view` 超了 100 ms 预算以及 `ms`；再对照 `query.done` 的 `code`（`cancelled` 表示同槽被更新的查询打断，属正常；`starting` 表示启动尚未就绪；`index` 表示读 SQLite 失败）与 `rows`，并看 `stat.spread(name = "query.ms")` 的 p50/p99 |
| **精修失败或停在草稿** | 先搜 `command.done`（`Refine`）、`job.done`（`refine.prepare`、`write`）、`refine.state`、`job.again` | 录音和导入后默认保留草稿。手动发起后，`refine.prepare` 返回 `keys.none` 表示缺钥匙。看 `refine.state` 到 `Failed` 时的 `why`，`keys.async_refused` 需换钥匙后重试，`transcription.uncertain` 核对原任务且不重交该段，`transcription.failed` 表示任务失败或已清理且没有本地结果，手动重试可能再次收费。`job.again` 表示可重试故障正在退避 |
| **主持对外异常或崩溃残房** | 先搜 `host.state`、`host.room`、`host.recover`、`server.sweep` | 先看 `host.state` 的 `from -> to`、`outbound` 与 `viewers`，再对照 `host.room` 的 `action`（`make`/`slot`/`gone`）与 `code`（`room.owner`/`room.rooms`/`offline` 等）；若崩溃后重启仍担心外面有残房，看 `host.recover(code = "ok" / "gone")` 与服务器侧 `server.sweep(removed)` |
| **字幕窗不显示、位置错乱或穿透点不到** | 先搜 `shell.captions`、`shell.captions.style`、`command.done(kind = "CaptionGeometry")` | 看 `shell.captions(shown, code)` 确认窗口是否存在或调用失败；看 `shell.captions.style` 的 `scene`、`top`、`pass`（穿透点击）、`full`（全屏）与 `code`；若开启穿透点击后无法拖窗，在主窗口「字幕窗 · 场合与设置」关闭锁定或重置窗口位置即可 |
| **知识库词表没生效、文件提词失败或 AI 标题没生成** | 先搜 `topic.saved`、`topic.context`、`titles.done`、`job.done(kind = "titles")` | 建/改/提词看 `topic.saved(op, pinned, terms, code)`（如 `topic.limit` 超 10,000 字、`topic.file.big` 超 512 KiB、`topic.file.format` 非支持文本格式）；核对现场或精修是否带入主题看 `topic.context(where = "live" / "refine", topics, terms, pairs, text_chars)`；标题未更新看 `titles.done`。`titles.unavailable` 表示未启用自动命名或模型不可用，`titles.empty` 表示没有可用原文，`titles.manual` 表示已有标题，`titles.stale` 表示文字稿版本或标题已变，`recording.gone` 表示录音已移除。模型管理错误看 `titles.model` |
| **0.8 旧录音没搬过来或部分失败** | 先搜 `migrate.done`、`job.start` / `job.done(kind = "move")`、`job.done(kind = "index.sync")` | 看 `migrate.done` 的 `moved`、`already`、`skipped` 与 `code`：`code = "migrate.missing"` 表示旧库存在但未跑过 0.8.6 交接；`code = "ok"` 且 `skipped > 0`（级别 `warn`）说明部分损坏条目被隔离并记入 `State.unmoved`（上限 32 条，见 `migrate.handover` / `migrate.audio` / `migrate.key`），其余有效录音均已搬入且可查；`moved = 0` 且 `already > 0` 属幂等重跑正常现象 |
