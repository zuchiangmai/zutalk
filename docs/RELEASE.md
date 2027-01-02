# 发布、应用内更新与 0.8.7 交接

> 2026-11-26（原稿 2026-11-16，P7-02 收拢升级，并按现行 0.8.6 现状对齐为 0.8.7 交接）。新版怎么自己更新、负责人发一版（v0.9.0 及之后）要做的事、在旧仓库 `release/0.8` 分支发 0.8.7 交接版并经 Sparkle 跳到新版、服务器与边缘反代部署，以及发布前真机与 8 小时手工验收清单。设计落在哪里见 `DESIGN.md` §5.10。

## 1. 应用怎么更新自己

生成 `latest.json` 前，可以在发布文件夹内放入 UTF-8 纯文本 `release-notes.txt`。生成脚本将说明写入 `notes`，客户端下载并验证更新后最多展示前 2048 个字符。不提供说明时只展示版本和状态。本地开发版不连接更新服务。

- 外壳用 Tauri 官方的更新插件 `tauri-plugin-updater`，版本锁在 `=2.13.2`。启动时看一次，之后每 6 小时（`LOOK_MS`）看一次，直到下到一个比自己新的版本、并用配置里的公钥核对过签名；首页右下角的「版本与更新」会显示已就绪的版本。打开后可以查看版本说明。
- 可以点「重启并更新」，也可以选择「退出时安装」或让当前版本的提示静默 24 小时。退出时安装只对本次运行有效，关闭 Mac 窗口只是隐藏，需真正退出。退出清理后核心仍然忙就跳过安装。录音、导入、主持、驻地模式及后台任务进行时暂停安装。立即安装后重启，退出安装后由用户下次打开。装不上说 `update.install`，下好的版本留着，可以再按。录音的转写如果正写到一半，重启后照崩溃恢复的路重写，不丢字。
- 找不到、下不来、签名不对，都说一次 `update`，直到某次看得顺利；每次检查都写结构化事件 `update.look`（`none` / `ready` / `update`）。
- 页面没有更新插件和剪贴板插件的权限：`app/capabilities/default.json` 仅授予 `main`、`captions` 两个窗口 `core:default`、`core:window:allow-start-dragging`、`dialog:default`，且 CSP 锁在 `default-src 'self'`；看、下、装都在外壳里。开发构建（`tauri dev`）不看，它没有装好的应用可替换。
- 正式版只使用 `app/tauri.conf.json` 的 `plugins.updater.endpoints`，现在是 GitHub 上最新一个 Release 里的 `latest.json`：

  `https://github.com/zuchiangmai/ZuTalk/releases/latest/download/latest.json`

  各平台去哪里下、签名是什么，都写在这个 JSON 里，是数据；平台的差别是 `scripts/updates.py` 里 `KINDS` 表的一行。

## 2. 签名钥匙（只做一次）

这是 Tauri 的 minisign 钥匙对，和旧版 Sparkle 的 Ed25519 钥匙不是同一把。私钥只放在负责人这台 Mac 的登录钥匙圈里，服务名 `zutalk-update`，不进仓库、不进 CI；公钥写进 `app/tauri.conf.json` 的 `plugins.updater.pubkey`，随仓库提交。公钥是空的时候，`scripts/updates.py` 拒绝写清单，所以发不了版。

```sh
cargo install tauri-cli --locked             # 已经有 `cargo tauri` 就跳过
K="$(mktemp -d)/zutalk-update.key"
cargo tauri signer generate --ci -w "$K"     # 不设口令：私钥只放钥匙圈，钥匙圈本身是加密的
pbcopy < "$K"
security add-generic-password -a "$USER" -s zutalk-update -U -w "$(pbpaste)"
pbcopy < /dev/null                           # 清掉剪贴板
security find-generic-password -s zutalk-update -w | awk '{print length($0)}'
tr -d '\n' < "$K" | wc -c                    # 和上一行的数一样，才算存全了
cat "$K.pub"                                 # 公钥：贴进 app/tauri.conf.json 的 pubkey，提交
rm -P "$K"
```

私钥丢了，已经装好的应用就再也认不出新版本，只能每个人手动重装一次。所以另在负责人的密码管理器里存一份。用的时候一律 `security find-generic-password -s zutalk-update -w` 直接喂给命令或环境变量，不打印、不写进文件。

### 2.1 双端自动打包和发布

1. 按下节同步版本并跑门禁。正式版用 `vX.Y.Z`，测试版用 `vX.Y.Z-beta.N`，标签必须对应已审核的同版本提交。将标签推到 GitHub 后，`.github/workflows/desktop-release.yml` 只读拉取源代码，分别构建通用 Mac 应用、DMG 和 Windows x64 NSIS。产物保留 14 天。工作流没有发版权限，也不接触发布密钥。
2. 在发布 Mac 上准备已登录的 `gh`、Python 3.11+ 和支持 `signer sign --app-version` 的 `cargo tauri`。使用有完整历史和标签的干净检出，切到这个发布标签。在 Actions 查看成功的「ZuTalk desktop packages」运行编号。先运行 `python3 scripts/desktop_release.py --run <运行编号>`，只校验工作流、提交和双端产物，预览上一个正式版以来的非合并提交标题。检查这些标题适合公开后再继续。
3. 运行 `python3 scripts/desktop_release.py --run <运行编号> --publish`。本机从钥匙串取出更新密钥，用版本号签两个更新包，写出 `release-notes.txt`、`latest.json` 并发布。正式版必须连同上一版保留的 `appcast.xml` 一起发布。测试版创建预发布，并将预发布标签 `beta` 下的 `latest.json` 更新到新版；该标签需允许覆盖清单。测试版永远不标记 Latest。发布后检查两端下载链接与版本，使用隔离账户从前一个版本验收。
4. 更新签名只供 Tauri 客户端验证。当前打包仍为 macOS 临时签名，未使用 Apple Developer ID、公证或 Windows Authenticode。不要把更新验签成功当成首次安装已经通过 Gatekeeper。

### 2.2 内部测试包与 Nightly Pre-release（不触发全量推送）

为避免内部验收阶段影响线上正式用户，仓库提供独立工作流 `.github/workflows/prerelease.yml`（不触碰 `Latest` Release，不生成或上传 `latest.json` / `appcast.xml`，也不接触更新签名私钥）：

- **`preview`（分支内部测试包，手动触发默认项）**：在 GitHub Actions 选择 **ZuTalk Nightly & Preview** → **Run workflow**，可选任意分支（含 PR 分支），动态生成 `X.Y.(Z+1)-preview.YYYYMMDD.<run_number>` 版本号（不改动分支代码或 `Cargo.toml`）。默认采用 `[profile.preview]`（继承 `release` 但关闭薄 LTO、16 路并行代码生成）且 `macos_arch` 默认 `arm64`（可按需切为 `universal`），编出 macOS DMG（带 10 秒冷启冒烟验证）与 Windows x64 安装包及 `SHA256SUMS`，全部通过后创建 **Draft Release**（仅仓库成员可见下载，绝不公开）。
- **`nightly`（`main` 预发布）**：在 `main` 上手动选择 `nightly` 或每日定时（UTC 18:08，仅在 `main` 相比上次 Nightly 有新提交时构建）触发，动态生成 `vX.Y.(Z+1)-nightly.YYYYMMDD.<run_number>`，强制使用 `release`（薄 LTO）与 `universal` 双架构，先传完双端草稿再原子公开为 **GitHub Pre-release**（`--prerelease --latest=false`）。
- **构建缓存与不可变产物复用**：三条工作流均接入 `Swatinem/rust-cache` 复用第三方 Rust 依赖编译产物（按平台、架构、profile、工具链与编译期服务端地址隔离；`nightly` 与正式发版 `desktop-release.yml` 共用同键缓存，`regression.yml` 仅在 `main` 写回以控制仓库 10 GB 缓存配额）；macOS 端不可变的 0.8 迁移助手 `build/handover/zutalk-handover-08` 按 `HANDOVER_08_REF` 独立缓存并校验复用；`@tauri-apps/cli` 固定在 `ui/package.json` 的 `devDependencies` 中复用既有 npm 缓存。
- **一键暂停/恢复定时 Nightly**：通过仓库变量控制，无需改工作流文件：
  - 暂停：`gh variable set PAUSE_NIGHTLY --body true -R zuchiangmai/zutalk`
  - 恢复：`gh variable delete PAUSE_NIGHTLY -R zuchiangmai/zutalk`
- **自动回归正式版**：按 SemVer 规则，`0.9.41-preview.*` 与 `0.9.41-nightly.*` 均低于 `0.9.41`；内部验收通过后按 §2.1 正式签名发布 `v0.9.41`（`Latest`），装有内部测试包的机器也会随全量用户自动升级到正式版。

客户端默认使用正式版。选择测试版并重新打开后，同时检查正式版和 `https://github.com/zuchiangmai/ZuTalk/releases/download/beta/latest.json`，选版本更高者。切回正式版不会降级。切换生效前会取消退出安装并隐藏旧渠道的安装按钮。客户端只缓存一个完整更新包；重新启动后需要联网拿到对应渠道的新清单，并用内置公钥重新验证缓存的内容和签名版本。校验失败就重新下载。离线不会直接执行缓存。没有动态加载远程 JavaScript。

## 3. 发一版

1. **升版本（4 处同步检查点，由 `app/tests/updates.rs::release_versions_and_manifests_are_aligned` 守护）。**
   - 根目录 `Cargo.toml` 的 `workspace.package.version`（5 个成员 crate 均继承 `version.workspace = true`）；
   - `core/Cargo.toml` 与 `server/Cargo.toml` 里 `zu = { version = "<版本>", path = "../zu" }`；
   - `ui/package.json`（及 `ui/package-lock.json` 顶层自身字段）的 `"version"`；
   - `app/tauri.conf.json` 的 `bundle.macOS.bundleVersion` 加一（省略顶层 `"version"` 由 Tauri v2 继承 `app/Cargo.toml`）。构建号接着旧版往上数，永不复用（0.8.5 是 65，0.8.6 是 66，0.8.7 是 67，0.8.8 是 68，新版第一版 v0.9.0 是 69）。
2. **门禁。** 在仓库根目录跑全仓门禁，覆盖 `rustfmt`、`clippy -D warnings`、全部 10 个 `scripts/build/rules/*.sh`、全部 Rust 测试与 UI `check` / `test` / `build`（含 `index.html`、`captions.html`、`viewer.html` 三入口）：

   ```sh
   RUSTC_WRAPPER="" scripts/build/check.sh
   ```

3. **在 Mac 上构建、签名（含内置一次性 0.8 交接 helper，支持 0.8.5/0.8.6 一跳直升）。** 在仓库根目录跑。通用二进制，一份给 Apple 芯片和 Intel 两种 Mac。`app/src/main.rs` 默认连生产城邦主机 `https://zuchiangmai.com`（`/.well-known/zu-svc/zutalk/*` 配额、实时钥匙、录后转写与翻译）及房间中继 `https://zutalk.exe.xyz`（可用 `ZUTALK_SERVER` 与 `ZUTALK_ROOMS` 覆盖；切勿把 `ZUTALK_SERVER` 错设为房间中继地址）：

   ```sh
   rustup target add aarch64-apple-darwin x86_64-apple-darwin
   # 先从不可变的 release/0.8 编出通用二进制 build/handover/zutalk-handover-08（只需编一次）
   bash scripts/build/build-handover-08.sh

   TAURI_SIGNING_PRIVATE_KEY="$(security find-generic-password -s zutalk-update -w)" \
   TAURI_SIGNING_PRIVATE_KEY_PASSWORD="" \
   ZUTALK_SERVER="https://zuchiangmai.com" \
   ZUTALK_ROOMS="https://zutalk.exe.xyz" \
   cargo tauri build --target universal-apple-darwin \
     --config '{"bundle":{"macOS":{"files":{"Helpers/zutalk-handover-08":"../build/handover/zutalk-handover-08"}}}}'
   test -x target/universal-apple-darwin/release/bundle/macos/ZuTalk.app/Contents/Helpers/zutalk-title
   ```

   `target/universal-apple-darwin/release/bundle/` 下面：`macos/ZuTalk.app.tar.gz` 和它的 `.sig` 给更新用；`dmg/ZuTalk_<版本>_universal.dmg` 给新装的人，也给 Sparkle 那一跳（§4）。`codesign --verify --deep --strict` 核一下 `macos/ZuTalk.app`：整包是 ad-hoc 签名（配置里 `signingIdentity: "-"`），和旧版一样。后续如切到 Apple Developer ID 签名与公证，将 `signingIdentity` 改为证书名并在构建后跑 `xcrun notarytool submit ... --wait` + `xcrun stapler staple`，再核对 `spctl --assess --type execute`。
4. **Windows、Linux（三平台打包与图标补齐）。**
   - 仓库附带各平台图标。在 macOS 上修改图标后，从仓库根目录运行 `swift scripts/icons.swift`，同时生成桌面图标和小尺寸单色模板。打包时将 `ui/src/ds/zutalk.svg` 作为 `Contents/Resources/ZuTalkTemplate.svg` 放入 macOS 应用。
   - 在 Windows / Linux 机器上构建时不签（同样显式传 `ZUTALK_SERVER` 与 `ZUTALK_ROOMS`）：
     `ZUTALK_SERVER="https://zuchiangmai.com" ZUTALK_ROOMS="https://zutalk.exe.xyz" cargo tauri build --config '{"bundle":{"createUpdaterArtifacts":false}}'`
   - 把产物 `bundle/nsis/ZuTalk_<版本>_x64-setup.exe` 或 `bundle/appimage/ZuTalk_<版本>_amd64.AppImage` 拷回本机 Mac 上签名，私钥不离开本机 Mac：

     ```sh
     TAURI_SIGNING_PRIVATE_KEY="$(security find-generic-password -s zutalk-update -w)" TAURI_SIGNING_PRIVATE_KEY_PASSWORD="" \
     cargo tauri signer sign --app-version <版本> <文件>   # 签名必须包含清单中的版本
     ```

     Linux 只有 AppImage 支持应用内自更新。
5. **写清单。** 把要发的文件放进一个空文件夹：每个更新文件挨着它的 `.sig`，再加上 DMG。然后：

   ```sh
   python3 scripts/updates.py <文件夹>
   ```

   它从 `Cargo.toml` 读版本，从 `app/tauri.conf.json` 读地址和公钥，写出 `<文件夹>/latest.json`。下载地址按地址推出来：`…/releases/download/v<版本>/<文件名>`，所以仓库名不会抄错。有一个文件不是用配置里那把钥匙签的、没有 `.sig`、同一个平台有两个文件，或者一个更新文件都没有，它就什么都不写，退出 1。
6. **发布。** 在 `zuchiangmai/ZuTalk` 建 `v<版本>` 的 Release，标为 Latest，传上文件夹里的全部文件，再加上 Sparkle 那一跳的 `appcast.xml`（§4）：

   ```sh
   gh release create v<版本> --repo zuchiangmai/ZuTalk --latest --title "ZuTalk <版本>" \
     --notes-file <说明> <文件夹>/* <appcast.xml>
   ```

   传完下载 `…/releases/latest/download/latest.json` 看一眼，版本对、各平台的地址都打得开。

## 4. 在 `release/0.8` 发 0.8.7 交接版与 Sparkle `zu` 频道跳跃

旧版（0.8.x）用 Sparkle 读 `https://github.com/4seas-community/ZuTalk/releases/latest/download/appcast.xml`（仓库如转到 `zuchiangmai/ZuTalk` 靠 GitHub 重定向）。旧版已发布到 `0.8.6`（构建号 `66`），最后一版是 `0.8.7`（构建号 `67`）：它把录音交接给新版，交接完才看得到新版（[migrate.md](migrate.md) §4）。新版打开即自动把 0.8 录音搬入本机书架（无需登录 `did:zu` 即可查看和使用），后续登录 `did:zu` 再无缝领回。

### 4.1 在 `release/0.8` 构建并发布 0.8.7（构建号 67）

以下命令在旧版保护分支 `release/0.8` 上运行：

```sh
cd /Users/kant/Zuzalu/zulangue
git checkout release/0.8

# 1. 核对当前处于 0.8.6（构建 66）且补丁已落盘 / 升版到 0.8.7（构建 67）
git status --short
grep '^version = ' Cargo.toml

# 2. （若尚未应用）预检并应用 0.8 交接补丁（含 handover.rs、LibraryHandover.swift、channel = "zu"）
git apply --check /Users/kant/Zuzalu/zutalk/docs/migrate-0.8.patch
git apply /Users/kant/Zuzalu/zutalk/docs/migrate-0.8.patch

# 3. 升版到 0.8.7（同步 Cargo.toml、MARKETING_VERSION = 0.8.7、CURRENT_PROJECT_VERSION = 67）
just bump 0.8.7

# 4. 检查 FFI 编译、重新生成 UniFFI Swift 绑定并同步 Xcode 工程，随后构建本地 .app（产出 build/app/ZuTalk.app）
cargo check -p vt-ffi
just dev                   # 只编 Rust FFI、生成 UniFFI Swift 绑定并同步 ZuTalk.xcodeproj
just build-local-app       # 调用 xcodebuild 产出 build/app/ZuTalk.app

# 5. 用真实 175 条录音目录副本在隔离 HOME 下启动一次，核对 handover/ 完整且原库未改
TMP_HOME="$(mktemp -d)"
mkdir -p "$TMP_HOME/Library/Application Support"
cp -R "$HOME/Library/Application Support/ZuTalk" "$TMP_HOME/Library/Application Support/ZuTalk"
CFFIXED_USER_HOME="$TMP_HOME" open -W build/app/ZuTalk.app
ls -la "$TMP_HOME/Library/Application Support/ZuTalk/handover/"
jq '.recordings | length' "$TMP_HOME/Library/Application Support/ZuTalk/handover/index.json"
# 核对完后删除临时目录：rm -rf "$TMP_HOME"

# 6. 跑旧仓门禁并发布 v0.8.7（构建 67）；注意必须显式传入与 `git remote get-url github` 一致的 GITHUB_REPOSITORY 及 GITHUB_REF_NAME
#    生成的 appcast.xml 位于 build/dmg/appcast.xml，妥善保存供 §4.2 合并
just ci-check
GITHUB_REPOSITORY="<与 git remote get-url github 一致，如 4seas-community/ZuTalk 或 zuchiangmai/ZuTalk>" \
GITHUB_REF_NAME="v0.8.7" \
just release-sparkle-adhoc   # 或带同样环境变量跑 just release-ship 打 tag 并发布到 GitHub
```

### 4.2 生成主频道签名 `appcast.xml`（让 0.8.5 / 0.8.6 / 0.8.7 / 0.8.8 直接一跳升到 v0.9.0）

Sparkle 装新版，要四件事都成立：

- **同一个应用。** bundle id `xyz.voice.zutalk`，包名 `ZuTalk.app`：配置里的 `identifier` 和 `productName`。系统给的麦克风、录屏授权跟着 bundle id 走，不用重来。
- **构建号比 68 大。** `bundle.macOS.bundleVersion`，v0.9.0 是 `69`。Sparkle 拿已装那份的构建号和新包里的比，新的不大就当降级攻击，不装。
- **整包签名有效。** ad-hoc，`signingIdentity: "-"`；包内已附带 `Contents/Helpers/zutalk-handover-08`（由 `scripts/build/build-handover-08.sh` 从 `release/0.8` 构建），0.9.0 首次启动遇到尚未交接的 0.8.5 / 0.8.6 旧库会自动调用该 helper 就地生成 `handover/` 再搬运，无需用户中转 0.8.7。
- **用旧版的钥匙签进默认主频道（不加 `<sparkle:channel>zu</sparkle:channel>`）。** DMG 用旧版 Sparkle 的 Ed25519 私钥签，appcast 本身也要签（旧版开了 `SURequireSignedFeed`）。那把私钥在这台 Mac 的登录钥匙圈里，账户名是改名前的 `Zulangue`。因为走默认主频道，`0.8.5`（build 65）、`0.8.6`（build 66）、`0.8.7`（build 67）、`0.8.8`（build 68）都会在应用内自动更新时直接一跳升级到 `v0.9.0`（build 69）。

前三件由 `app/tests/updates.rs` 守着。做法：用旧仓库 `release/0.8` 的 `justfile` 里 `sparkle-appcast` 下的同一份 Sparkle 2.9.4 工具（下载地址和 SHA-256 照抄那里）：

```sh
mkdir hop
cp target/universal-apple-darwin/release/bundle/dmg/ZuTalk_0.9.0_universal.dmg hop/
<Sparkle 工具>/bin/generate_appcast --account Zulangue \
  --download-url-prefix "https://github.com/zuchiangmai/ZuTalk/releases/download/v0.9.0/" \
  --maximum-versions 1 -o hop/appcast.xml hop
# 因 0.9.0 为 Tauri 应用（Info.plist 无 SUPublicEDKey），需用 sign_update 显式为 DMG 与 appcast.xml 签名并校验：
DMG_SIG="$(<Sparkle 工具>/bin/sign_update --account Zulangue -p hop/ZuTalk_0.9.0_universal.dmg)"
# 将 sparkle:edSignature="$DMG_SIG" 写入 <enclosure .../> 后再签 feed 本身：
<Sparkle 工具>/bin/sign_update --account Zulangue hop/appcast.xml
<Sparkle 工具>/bin/sign_update --account Zulangue --verify hop/ZuTalk_0.9.0_universal.dmg "$DMG_SIG"
<Sparkle 工具>/bin/sign_update --account Zulangue --verify hop/appcast.xml
```

`hop` 里只放新版 `ZuTalk_0.9.0_universal.dmg`（不要放旧版 DMG，也不要加 `--channel zu`）。生成后核对 `hop/appcast.xml`：`sparkle:version` 是 `69`、`sparkle:shortVersionString` 是 `0.9.0`、**没有 `<sparkle:channel>`**，且 `sparkle:edSignature=` 和 `<!-- sparkle-signatures:` 都在。然后随 §3 第 6 步一起上传。

以上是首次交接的历史步骤。当前线上 v0.9.40 的 `appcast.xml` 指向同版通用 DMG。后续正式版沿用这份文件，保留它和历史版本引用的安装包。发布脚本核对安装包与订阅源两处签名标记，并核对整份文件与已知的 v0.9.40 文件摘要一致。若有意更换桥接版本，先验证新文件的 Sparkle 签名及旧版升级流程，再更新脚本中的 `BRIDGE_SHA256`。

## 5. 服务器与前端边缘部署配置

### 5.1 服务器环境变量（`server/src/main.rs` 全部 22 项）

`zutalk-server` 单进程启动，全部配置来自以下 22 个环境变量（与源码逐一核对）：

| 环境变量 | 默认值 | 单位 / 格式 | 敏感级别 | 用途 |
|---|---|---|---|---|
| `ZUTALK_DATA` | `data` | 目录路径 | 普通 | 持久化账本（SQLite）、临时房间与 `<ZUTALK_DATA>/logs/zutalk-server.jsonl` |
| `ZUTALK_LOG` | `info` | `info` / `debug` | 普通 | 日志级别；`debug` 开启每分钟 `server.sweep` 等调试日志 |
| `ZUTALK_LISTEN` | `127.0.0.1:8000` | `ip:port` | 普通 | HTTP 监听地址（由边缘反代终结 TLS 后转发） |
| `ZUTALK_ORIGIN` | `http://127.0.0.1:8000` | URL 前缀 | 普通 | 对外公开源站地址（如 `https://talk.example.org`），用于拼观众链接 `.../r/<id>#<key>` |
| `ZUTALK_CITIES` | `""` | 逗号分隔城的 DID | 普通 | 本服务器服务的城（决定 0189）。一条 `talk/grant` 的 `to` 是其中一座城、签名者在额度的 `at` 时是该城在任协调者，才收下。服务器从城的 DID 文档里 `#pol`（类型 `city`）的地址取城的治理链（`to=<城>&type=city/role&all` 与 `city/invite`，翻完 `next`），逐条验签后按 `specs/city.md` 的六条规则算；不另配主机地址。链缓存 5 分钟（`CITY_TTL_MS`）；签名者不在任时最快 10 秒（`CITY_REFETCH_MS`）重取一次，新任命不必等缓存过期。拒绝码：`coordinator`（403，不在任）、`city`（403，额度不是给所服务的城）、`city-doc`（502，城的 DID 文档没有 `#pol` 城入口）、`city-host`（502 取不到或答复不可用；504 超时）、`directory`（502，目录取不到）。启动时任一项不是 DID 就报错退出 |
| `ZUTALK_COORDINATORS` | `""` | 逗号分隔 DID | 普通 | **仅作过渡**：列表内签名者签的额度照旧收下，不看城的链，也不问主机。新做法在正式站跑通后删掉这一项（决定 0189） |
| `ZUTALK_DAILY_SONIOX` | `40` | 次 / UTC 日 | 普通 | 社区成员每日 Soniox 临时钥匙租借上限（`DEFAULT_DAILY_SONIOX_TIMES`） |
| `ZUTALK_DAILY_OPENROUTER` | `30` | 次 / UTC 日 | 普通 | 社区成员每日 OpenRouter 临时钥匙租借上限（`DEFAULT_DAILY_OPENROUTER_TIMES`） |
| `INVITES_URL` | `https://zulangue-invite.exe.xyz` | URL | 普通 | 0.8 旧版邀请服务地址，认领旧邀请时调用其 `POST /v1/retire` |
| `INVITES_TOKEN` | `""` | Bearer 密钥 | **机密** | 旧邀请服务的管理员口令（须与旧服务 `ZULANGUE_ADMIN_TOKEN` 一致），绝不写日志 |
| `SONIOX_URL` | `https://api.soniox.com` | URL | 普通 | Soniox 上游 API 根地址 |
| `SONIOX_API_KEY` | `""` | API 密钥 | **机密** | Soniox 主钥匙，用于换发短期临时钥匙，绝不写日志或离机 |
| `SONIOX_MICROS_PER_SECOND` | `50` | µ$ / 秒 | 普通 | Soniox 单秒音频计费估算（0.8 实测约 46 µ$/s 含翻译） |
| `SONIOX_SESSION_CAP_S` | `300` | 秒 | 普通 | 单次 Soniox 临时钥匙最长有效期（整段计费，短周期便于在停顿处换钥匙） |
| `OPENROUTER_URL` | `https://openrouter.ai/api/v1` | URL | 普通 | OpenRouter 上游 API 根地址 |
| `OPENROUTER_MANAGEMENT_KEY` | `""` | Provisioning 密钥 | **机密** | OpenRouter 管理钥匙，用于签发带限额的子钥匙，绝不写日志或离机 |
| `OPENROUTER_SLICE_MICROS` | `100000` | µ$ / 次 | 普通 | 单次 OpenRouter 子钥匙限额切片（$0.10，长文可续租） |
| `ZUTALK_OPS_KEY` | 未设置 | ≥16 字节口令 | **机密** | 打开只读监控页 `/ops*`（Bearer 或 HTTP Basic 密码）；未设置时监控页全部返回 `404`；短于 16 字节则启动报错 |
| `ZUTALK_SOURCE_HEADER` | 未设置 | HTTP 请求头名 | 普通 | 边缘反代透传客户端 IP 的头名（如 `X-Forwarded-For` 或 `CF-Connecting-IP`，仅内存限速用，不落库不写日志）；未设置则用 TCP 对端地址 |
| `TELEGRAM_BOT_TOKEN` | 未设置 | Bot Token | **机密** | Telegram 告警机器人令牌，须与 `TELEGRAM_CHAT_ID` 成对设置；未设时告警只写本地日志 |
| `TELEGRAM_CHAT_ID` | 未设置 | 群/频道/用户 ID | 普通 | 接收新崩溃、错误突增、上报中断与每日汇总的 Telegram 会话 ID |
| `TELEGRAM_API` | `https://api.telegram.org` | URL | 普通 | Telegram Bot API 根地址（默认官方地址，通常不改） |

### 5.2 前端边缘反代、遥测路由与 exe.dev 部署清单

- **观众页 `/r/*` 静态托管与同源反代**：
  - 将 `ui/dist/`（包含 `viewer.html` 与 `assets/*`）静态托管在 `ZUTALK_ORIGIN` 同一源下；
  - 将所有 `GET /r/*` 路径重写（内部 rewrite，保留浏览器 URL 里的 `#<key>` 片段，片段永不发往服务器）到 `viewer.html`；
  - 将 `zutalk-server` 的全部 16 条路由（与 `server/src/lib.rs::ROUTES` 一一对应）反代到 `ZUTALK_LISTEN`：
    - `GET /healthz`（健康检查）
    - `POST /v1/errors`（旧版匿名错误计数，保留兼容）
    - `POST /v1/telemetry`（新版随机安装编号遥测批次，请求体上限 32 KiB）
    - `POST /v1/telemetry/forget`（关闭遥测或重置编号时请求删除该安装编号数据）
    - `POST /v1/feedback`（一键反馈与可选诊断包 ZIP，请求体上限约 10.7 MiB，反代需放行至少 `12M` 请求体）
    - `GET /ops`、`GET /ops/install`、`GET /ops/feedback`、`GET /ops/feedback/bundle`（运维只读页与诊断包下载，须透传 `Authorization` 头）
    - `POST /grants`、`POST /quota`、`POST /lease`、`POST /claim`
    - `POST /rooms` 与 `GET /rooms/{id}/events`（SSE 直播长连接，关闭反代缓冲 `proxy_buffering off` 并放宽读超时）
    - `GET` / `POST` `/.well-known/zu-relay/*`（扫码登录一次性中继房）
- **数据目录新增内容（`<ZUTALK_DATA>` 下）**：
  - `<ZUTALK_DATA>/telemetry.db`（及 `-wal`/`-shm`）：SQLite 单文件，含 `installs`、`events`、`daily`、`active`、`signatures`、`alerts`、`feedback`、`meta` 表；原始事件与反馈自动清理保留 30 天，日聚合保留 13 个月（396 天）。
  - `<ZUTALK_DATA>/feedback/<8位回执码>.zip`：权限 `0600`，仅存未解压的诊断包，30 天到期自动删除，总占用硬上限 `STORE_MAX_BYTES = 2 GiB`。
- **磁盘占用估算**：
  - 遥测表按每条原始事件（含索引）约 400 B 估算：100 日活安装 × 每日约 20 条 ≈ 800 KB/天，30 天约 **24 MB**；极端满载（`DAY_MAX_EVENTS = 200,000`/天）上限约 80 MB/天、30 天约 **2.4 GB**。
  - 13 个月按日聚合表体量极小（通常 < **10 MB**）。
  - 反馈诊断包硬上限 **2 GiB**（单个 ≤ 8 MiB、全站 ≤ 500 份/天、30 天自动清理）。
  - 建议 exe.dev 宿主机为 `<ZUTALK_DATA>` 预留至少 **5 GB** 可用磁盘空间。
- **创建 Telegram Bot 并获取 `TELEGRAM_CHAT_ID` 步骤**：
  1. 在 Telegram 中搜索 `@BotFather`，发送 `/newbot`，按提示起名并获得 Bot Token（妥善存入机密环境配置 `TELEGRAM_BOT_TOKEN`，切勿写入仓库或日志）。
  2. 新建用于接收告警的私有群（或直接给机器人发私聊），将刚创建的 Bot 拉入该群并在群内发一条任意测试消息（如 `/start`）。
  3. 用临时命令查询一次更新列表（命令执行后清理 shell 历史）：
     `curl -s "https://api.telegram.org/bot<你的BOT_TOKEN>/getUpdates"`
  4. 从返回的 JSON 中找到 `result[].message.chat.id`（私聊为正整数，群组通常为负整数如 `-100xxxxxxxxxx`），将其填进 `TELEGRAM_CHAT_ID`。
  5. 在 exe.dev 服务环境里设置 `ZUTALK_OPS_KEY`（用 `openssl rand -hex 24` 生成）、`ZUTALK_SOURCE_HEADER`（核对反代注入的真实头名）、`TELEGRAM_BOT_TOKEN`、`TELEGRAM_CHAT_ID`，重启服务并核对日志出现 `server.watch(pages=true, bot=true, header=true)`。
- **TLS 与边缘限流**：强制 HTTPS（HSTS），在反代层为 `/rooms/*/events` 放宽读超时，为 `/v1/feedback` 放开请求体至 `12m`，并为 `/v1/telemetry`、`/v1/feedback` 与建房/认领接口配置基础速率限制。
- **0.8 旧邀请服务退场接口**：在 `INVITES_URL` 所在服务上线 `POST /v1/retire`，核对 `Authorization: Bearer <INVITES_TOKEN>`（与 `ZULANGUE_ADMIN_TOKEN` 对齐），确保 0.8 邀请无感搬运至新版后立即在旧服务作废。

## 6. 发布前真机与 8 小时手工验收清单

以下项无法在无真麦克风、无真实云端 API 钥匙或无真机图形界面的 CI/沙盒中替代，发 v0.9.0 前须逐项实测勾选：

- [ ] **三平台音频硬件 7 项清单**（逐条对照 `core/tests/audio.rs` 文件头手工清单）：在 macOS、Windows、Linux 实测热插拔麦克风、系统声权限拒绝对话框、合盖睡眠恢复（>60 s 结束并封盘不丢录音）、暂停/继续与采样率切换，并跑通 `cargo test -p zutalk-core --test core_it audio:: -- --ignored`。
- [ ] **8 小时真机实录压测**：连续录音 8 小时（含屏幕常亮与切后台），核查内存无持续增长、实时字幕与录制尾延迟不漂移、日志轮换（8 MB × 5 份）正常、结束封盘与检索/回放/导出流畅，自检包 `Tally` 紧凑 JSON `≤ 8192 B`、`stats.full == 0`、`zutalk_log::refused() == 0`。
- [ ] **多显示器字幕窗与 WebView 视觉走查**：在 macOS / Windows / Linux 核查 4 个字幕场合（自看 / 字幕条 / 舞台全屏 / 面对面）的置顶、穿透点击、透明合成、拖拽位置记忆、窄窗/深浅色排版，以及 3 窗口（主窗 / 字幕窗 / 浏览器 `viewer.html`）的字体与对比度。
- [ ] **真实 Soniox / OpenRouter 钥匙读书会端到端实测**：配好真实钥匙跑通 `cargo test -p zutalk-core --test core_it live:: -- --ignored` 与 `--test core_it write:: -- --ignored`，再实际录制一场带主题包（词表 + 背景）的真实读书会，确认现场字幕、整场精修、自动 AI 标题/话题标签、仅用社区额度触发 `keys.async_refused` 降级提示与城邦交档流程正常。
- [ ] **`0.8.5 → 0.8.6 → 0.9.0` 升级与自更新实测**：在一台装有 `0.8.5`（带真录音副本）的 Mac 上依次执行「检查更新 → 装 `0.8.6`（写 `handover/`）→ 再检查更新 → 装 `0.9.0`」，核对录音无损搬入、麦克风/录屏授权保留；再在真机实测 Tauri 从 `latest.json` 覆盖 `/Applications/ZuTalk.app` 并重启。

## 7. 已知后续增强（不阻塞 v0.9.0）

- **签名里写版本号**：插件支持 `requireSignedVersion`，可防止「旧版文件配新版本号」降级。待构建机升级到会在 trusted comment 写入版本号的 `tauri-cli` 后，在 `app/tauri.conf.json` 的 `plugins.updater` 开启该项并同步在 `scripts/updates.py` 校验。
- **Apple Developer ID 签名与公证**：v0.9.0 沿用 ad-hoc 签名（与 0.8 一致，含 macOS 权限继承）；后续若申请 Developer ID 证书，按 §3 第 3 步切到签名公证并同步启用系统钥匙圈。
