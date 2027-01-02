# ZuTalk 0.9.40 功能与回归清单

适用于桌面端。用 [AGENTS.md](../AGENTS.md) 定位项目约束，产品与架构见 [DESIGN](DESIGN.md) 和 [PLAN](PLAN.md)，冲突处以 PLAN 为准。旧版故障见 [LESSONS](LESSONS.md)，可观测事件见 [EVENTS](EVENTS.md)，历史任务和决策见 [build](build/README.md)。本次核对的仓库没有单独的 SKILL.md、SPACE.md 或 spec.md。

以 [命令与设置](../core/src/app/proto.rs)、[查询](../core/src/view/query.rs)、[驻地](../core/src/out/venue.rs) 和 [页面](../ui/src/pages) 交叉核对。下表列出应验证的行为和对应测试入口。核心测试名相对于 core/tests，界面测试名相对于 ui/tests。一个测试组覆盖部分分支，具体设备和服务仍需在发布前验收。

## 用户操作和设置

| 场景 | 设置、行为与验收重点 | 自动化入口 |
| --- | --- | --- |
| 首次启动与重新打开 | 未登录能用本机身份录音。首次登录可认领本机数据，第二个身份不能重新认领。录制中登录按开始身份封存，再完成认领。检查升级迁移及中断恢复 | identity、adopt、migrate、migrate_scale、app |
| 初次使用 | 仅在未发现设置、账号、Soniox 密钥及录音的空白首次启动显示。逐页选界面语言、音频输入、字幕与语种。仅开启实时字幕时出现账户与个人密钥页。点击授权才开始本机试音，离页、切换设备、录音、场馆启动或满 30 秒即停止。示例字幕用本地文案，不调用识别。首次默认只录音，确认只发一次 Setup，跳过或 Esc 丢弃草稿。主动登录、创建、恢复及保存个人密钥单独执行，跳过不撤销。取消登录和登录成功都保留草稿。导入打断后不自动重开，可从通用重开 | app、shell |
| 匿名错误统计 | 引导末页和设置 → 关于可关闭，默认开启。仅正式构建使用 HTTPS 向配置的房间服务器 /v1/errors 发送应用版本、系统、架构及白名单错误码次数。无账号、设备名、音频、文字或安装标识。每分钟至多一批，失败即弃，不持久化。关闭丢弃未发送统计。服务端可见网络连接来源，发布前核对代理访问日志保留及隐私声明 | reporting、reports、shell、library_settings |
| macOS 菜单栏 | 启动后常驻，无需设置。最小化或关闭主窗口后用「显示 ZuTalk」恢复原页面。菜单显示输入来源，支持开始、暂停、继续、标记、二次确认停止和打开设置。录制计时取自音频采集时钟，暂停冻结。试音不显示录制计时。引导和身份弹窗打开时点开始只恢复主窗口。仅字幕或投屏期间注册找回快捷键，录音中退出二次确认并走正常收尾 | pump、shell、AppKit 实机验收 |
| 字幕显示 | 文字、背景及窗口行为分组，滑动时只预览，松手再提交。检查小窗口滚动、键盘调整、切换个人与投影互不覆盖。下拉菜单检查 Home、End、Enter、Esc、焦点恢复及深浅主题 | shell、library_settings、venue、captions_viewer |
| 身份与账号 | 扫码、核对、重扫、过期、取消、创建、恢复、复制并确认恢复资料。提交中防重复操作，错误能看见。退出清掉旧账号主题、额度、字幕和结果页，不删除本地资料 | identity、pol_host、identity_sheet、bus |
| 社区额度及个人密钥 | Soniox 转写和 OpenRouter 服务分开显示来源与每日余量。区分未加载、余额不足、预留、日限、重置。自有密钥拒绝后不能静默改用社区额度。刷新前不承诺恢复，恢复字幕由用户触发 | keys、pol_host、parallel、home_live、library_settings |
| 输入与音质 | sound 和 device 选择麦克风、系统或混音及具体设备。刷新设备、断开输入、静音、重采样。quality 的 Meeting、Podcast、Master 控制编码和文件大小，keep 控制保留期限 | audio、clock、codec、tape、tape2、keep、retain、monitor |
| 语音点阵 | 试音、录音和驻地模式使用采集电平。短音从中心向两端扩散，连续等音量输入仍有变化。超过 450 毫秒无新采样、暂停或采集中断立即收平。恢复采样后重新响应。隐藏窗口停止绘制，减少动态效果时只用静态帧。首页装饰和引导示例不访问麦克风 | home_live、shell、venue |
| 录制生命周期 | 开始、暂停、继续、重复开始、停止、录音中记笔记。启动失败不打开空结果，存储失败可见，停止后收尾、封存。退出账号后保留录音控制，停用旧账号字幕及重连，原账号结算 | app、recording、liveness、pol_host、notes、home_live、bus |
| 语种与字幕 | spoken 提示说话语言，shown 决定字幕和翻译列。record_only 关闭个人云字幕且保留语种，回看不报转写失败。测试多列、断线、低额度、手动恢复、字幕积压与缺口 | lang、live、frame、lines、water、view、home_live |
| 字幕窗口 | mode 选择观众或对话布局，caption 独立保存自用、横幅和舞台场景。验证行数、字号、字体、背景和透明度、明暗、位置、置顶、穿透、隐藏、全屏、锁定、窗口尺寸和恢复 | app/tests/windows、app/tests/native_panels、captions_viewer、home_live |
| 导入、转写与翻译 | 文件队列、损坏输入、取消、重启后继续。实时文字是草稿，手动精修使用完整音频。检查分段、说话人、语言和时间轴，取消时只清理匹配的远端任务与文件 | app、queue、write、parallel、takes、result_reader |
| 知识库 | 管理术语、记住词条、主题编辑和删除、文件导入、录制选择主题，检查提示词与账户边界 | glossary、topic、knowledge、home_live |
| 录音库与阅读 | 月份筛选、搜索、打开、定位与回听、编辑标题、句子、说话人及备注。检查删除、恢复、清除音频与文本保留，长列表按范围取数 | shelf、view、view_scale、retain、notes、library_settings、result_reader、scale_i8 |
| 标题和导出 | 本地标题模型下载、取消、移除、自动标题开关、生成与选用。复制转写、导出文字或保留的音频，检查扩展名和可用状态 | titles、export、audio_export、exports、result_reader |
| 活动与分享 | city 选择社区，核对日程和活动归属。准备主持、取消、开启或停止对外字幕、观众连接与恢复。归档时区分附音频和仅文本 | city、host、pol_host、agenda、room、host_outbound |
| 驻地 | enabled 开启驻地设置，显式开始采集。选择空间、热切换、静默时段与时区、定时暂停、恢复、手动封卷和结束。live_captions 控制实时字幕，stage_view 控制显示。关闭实时字幕仍会按驻地策略上传音频 | venue、vad、pol_host、venue.test.tsx |
| 后台同步 | 离线排队、崩溃重开、分片重试、切换所有者、回执去重。A 上传时切至 B，B 不得续传或看到 A 的队列，切回 A 才能恢复。无所有者的旧卷留在本地，不自动归给新账号 | venue、city、parallel、check-pol.mjs |
| 外观、交互和维护 | language 选择界面语言，检查系统主题、中英文排版、侧栏、托盘和图标。侧栏可用 ⌘B 或 Ctrl+B 折叠并记住选择，收起后仍能搜索、新建和打开设置。搜索用中性半透明遮罩，菜单浮层不挤正文。检查选中、滚动、焦点、输入法、Escape 和减少动效。设置为单层导航，默认打开通用。账户集中管理身份、额度、个人密钥，退出需再次确认。关于页检查更新、失败重试、忙时阻止重启以及本地诊断 | shell、words、motion、home_live、library_settings、app/tests/updates、app/tests/diagnostics |

## 档案与摘要边界

个人录音可选择归档到社区活动。驻地会把加密暂存的音卷按空间上传。两条路径没有提供整个本机录音库的双向镜像。自动标题、转写精修和内容摘要分别验收。驻地音卷的后续转写与摘要在 pol 的 packages/svc-venue/src/pipeline.ts，由服务端的转写器与内容整理器处理。ZuTalk 没有独立的通用摘要命令。

[互操作测试](../scripts/build/check-pol.mjs) 使用临时目录、合成音频和本地模拟 HTTP 服务。校验请求的签名、签发者、目的地、记录类型、内容标识、附件字节、音频魔数、分片次序、起始时间、原文与译文时间点、活动关联及档案读取。除实际提交给模拟服务的请求外，还包含用恢复出的分片构造并签名的录制中音卷。pol 服务测试使用替代模型，无法据此评判真实转写准确率、翻译或摘要质量。

## 复验方式

使用与 [GitHub Actions](../.github/workflows/regression.yml) 相同的 macOS 工具链。安装 Rust 1.96.0、rustfmt、Clippy、Node 24.24.0 和 Xcode 工具。在独立目录检出工作流固定的 pol 提交，安装其锁定依赖。不要让测试指向生产社区。

```sh
export RUSTUP_TOOLCHAIN=1.96.0
cargo fetch --locked
(cd ui && npm ci && npm run build)
bash scripts/build/check.sh
git diff --exit-code -- Cargo.lock core/bindings ui/package-lock.json
(cd target/pol && npm ci --no-audit --no-fund && ./node_modules/.bin/vitest run packages/app-kit/test/tape.test.ts packages/app-kit/test/materials.test.ts packages/app-kit/test/archive.test.ts packages/svc-venue/test/venue-pipeline.test.ts market/archive/test/venue-reel.test.tsx)
(cd target/pol && ./node_modules/.bin/vitest run packages/svc-zutalk/test packages/svc-kit/test/ai-budget.test.ts packages/svc-kit/test/quota.test.ts packages/svc-quota/test/ai-budget.test.ts)
node scripts/build/check-pol.mjs target/pol
```

本轮在 Node 26.15.1 上还发现 pol 的驻地预算测试写入 SQLite 整数列 ai_months.held 时收到实数。Node 24.24.0 上这五组测试通过。升级运行时之前应在 pol 单独复测预算预留和退款。

## 发布前人工验收

- 在专用测试设备上验证麦克风、系统音频、混音、权限拒绝、断开和重连。持续录音跨过五分钟封片点，在慢盘和低磁盘空间下检查漏音、间隙及提示。默认自动化跳过设备枚举与三个真实采集用例。
- 在测试社区用两个专用账号走扫码、身份恢复、额度变动、退出及重启，检查本机保留副本。在共用电脑上，退出后仍可能看到登录前的本机资料。按原设计，清除本机副本是独立的二次确认操作。
- 使用获准的测试密钥和非敏感语料验证两条默认跳过的真实语音服务测试，人工检查翻译、归档可见性和服务端摘要。检查重试不会重复结算。
- macOS 和 Windows 分别检查浅色、深色、缩放、长译文、托盘、外接屏、浮层、快捷键、签名安装与升级。工作流目前只跑 macOS，真实服务、硬件和签名发布不在自动化通过的范围内。

## 额度回归与上线条件

- 每一笔新赠额独立过期。先发 100、消费 99、再发 100，余额是 101。第一笔过期后剩 100。修改同一路径、同一收款人的金额或到期时间时，已用和已预留部分继续计算。月额度在下月 1 日 UTC 00:00 重置。所有可用来源按到期时间扣减，同时到期先扣月额度。结算和部分退款按原窗口所属月份及来源处理。
- 协调员签发的有效 ZuTalk 赠额允许超出个人和城市 AI 预算。只剩 60 时仍可使用完整的 100 赠额，城市账本记录全部实际支出。普通额度、其他服务、服务暂停及上游钱包余额不会因此解锁。字幕时间按当前费率和路数换算，翻译、标题、整段转写各用对应服务费率。用户可用额度与运营方的实际供应商成本分开核算。
- 服务端发布后，客户端通过 liveIntent 识别新协议。开播前落盘会话编号，多路发送时间相加后只向上取整一次。停录时保存最终用量。5 秒检查点降低崩溃漏记的风险。续租带累计进度。服务端同时检查实际经过时间及累计签发时长，允许一个窗口的重连余量。长暂停后可能需要新的预留，暂停本身不计入发送时长。旧主机无法提前确认会话编号，仍有响应丢失风险。
- 实时对账使用 Soniox 用量日志中与临时密钥绑定的会话、签发批次和通道编号。超过 45 分钟后检查已结算会话，按账号和原窗口补记缺额，补记上限为原预留。缺页、重复或异常证据不能当作零用量。异常会话单独跳过。超时自动结算的会话在日志完整且已超过两小时的宽限期后，未出现的密钥按未使用处理。检查依赖服务商日志、服务端密钥以及 7 天内保留的会话。无真实服务凭据时只验证模拟响应。
- 翻译与标题的请求去重限于同一服务进程、同一账号和方法，最多 256 个请求，成功后保留 10 分钟。重启或缓存淘汰后重试仍可能产生新费用。缺少目标译文时不缓存为成功，手动修复翻译使用独立请求标识。分段上传独立使用持久化任务键。
- 工作流固定已发布的 pol 用于兼容性回归。合并配套服务端修复后再更新固定版本，另跑 market/zutalk/test 和服务端额度测试。仅更新桌面端不会改变社区扣款策略。

## Standards

初审发现 4 类工程问题。优先处理录制等待同步和切换账号后遗留的任务，限制暂存扫描与后台任务，合并字幕开关的公共逻辑。仍需用真实慢盘测量分片关闭时的同步延迟。

## Spec

初审核对 5 项行为。跨账号上传及退出后继续使用旧账号字幕最严重，需在切换身份时隔离队列并关闭旧连接。仅录音不提示文字缺失，有真实日限时分服务展示。退出保留本机副本符合当前约定，手动清除仍需二次确认。

设置写入先更新内存，再由后台任务写入磁盘。命令被拒绝时引导保留草稿，后续磁盘写入失败时应用提示保存失败，本次运行仍采用已选设置。
