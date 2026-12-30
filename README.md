# Telegram 媒体下载器（FluxDown 插件）

> 版本：1.0.1 · 插件名：`telegram-media` · 许可证：GPL-3.0-only

本 README 面向使用者和贡献者，说明插件的作用、安装与登录流程、代理与缓存策略、从源码构建的方法，以及整体架构图。面向 AI 助手/开发者的工程约定、校验边界和测试清单见 [AGENTS.md](AGENTS.md)。

## 项目作用

这是一个 FluxDown 桌面端插件，为 Telegram Web（WebA `/a/`、WebK `/k/`，以及 `webz.telegram.org`）添加媒体下载入口。它解决两类下载场景：

- **直链媒体**：页面拿到可直接访问的媒体 URL 时，交给 FluxDown 直接下载。
- **虚拟 / 受限 / 页面内媒体**：blob、虚拟 URL、受限频道/群组媒体等无法直接下载的内容，由桌面端内置的 Rust 服务以独立授权的 Telegram 会话通过 MTProto 拉取，写入本地回环 HTTP 中继，再由 FluxDown 下载引擎按 Range 读取并落盘。

浏览器页面只负责选择媒体和展示进度；Telegram 登录、会话、代理出口和媒体字节都留在桌面端。页面显示桌面端已接受任务后，即使关闭 Telegram 标签页，FluxDown 中的下载仍会继续。

## 功能特性

- 支持 WebA / WebK 的媒体查看器、故事（Stories）、置顶播放器（Pinned）与普通消息媒体。
- 页面注入“用 FluxDown 下载”按钮、进度面板、取消/重试和 5 种界面语言（English、简体中文、繁體中文、Русский、မြန်မာ）。
- 同一媒体已在排队或传输时，重复点击会聚焦已有进度卡片。消息媒体优先按媒体 ID 区分同一相册的不同文件；没有媒体 ID 时按消息 ID 去重，故事按故事 ID 去重。
- 桌面端 **Telegram 推流** 视图：API ID / API Hash 登录、二维码扫码、两步验证、登录状态检查、退出登录、重置本地登录状态；点击运行日志旁的 **复制日志** 可将当前日志复制到剪贴板。
- 下载引擎按 HTTP Range 读取回环中继；Rust 服务通过最多 4 条独立授权的 MTProto 连接分块拉取，支持慢分块对冲、失败重试、断点续传缓存与按读取位置优先调度。
- 代理遵循 FluxDown 对 `https://web.telegram.org/` 的出口规则：直连、HTTP CONNECT、SOCKS4、SOCKS5；不确定出口时直接报错，不静默回退。
- 缓存跟随 FluxDown 默认下载目录（`.fluxdown-telegram-cache`），可在 **下载清理** 面板查看、清理未占用续传缓存和已结束记录。
- 内置 Rust 可执行文件（Windows x64 / Linux x64），无需额外安装解释器；登录会话位于宿主工作区（重装/升级保留、显式卸载整体清除），续传缓存位于下载目录下的 `.fluxdown-telegram-cache/`，均不写入安装目录。

## 架构图

```mermaid
flowchart LR
    subgraph PAGE["Telegram Web（浏览器）"]
        PIN["page/pinned.js<br/>主世界：WebK 查看器/置顶媒体标识"]
        LOC["page/locator.js<br/>隔离世界：定位稳定媒体标识"]
        TEL["page/telegram.js<br/>隔离世界：下载按钮/进度/轮询"]
    end

    subgraph PLUGIN["FluxDown 插件层"]
        MAIN["main.js<br/>RPC 鉴权 / 任务队列 / 参数校验"]
        RESOLVE["resolve.js<br/>解析回环中继 URL"]
        VIEW["ui/relay.js<br/>GPUI 视图 / 登录 / 代理 / 缓存清理"]
    end

    subgraph NATIVE["native/telegram-core（Rust，Windows 为 .exe）"]
        CORE["main.rs<br/>任务调度 / 分块 / 对冲重试"]
        ACCOUNT["account.rs<br/>会话 / 登录 / DC 连接池"]
        LOOKUP["lookup.rs<br/>消息解析 / 媒体校验"]
        RELAY["relay.rs<br/>127.0.0.1 回环 HTTP 中继<br/>稀疏缓存 / Range"]
    end

    ENGINE["FluxDown 下载引擎<br/>HTTP Range 读取"]
    TG["Telegram MTProto"]
    DISK["本地下载文件"]

    PIN -- "DOM 事件：媒体标识" --> LOC
    LOC --> TEL
    TEL -- "RPC：createMediaTask / queueMedia / mediaStatus" --> MAIN
    MAIN -- "syncReceiver 轮询与队列" --> VIEW
    VIEW -- "stdin/stdout NDJSON" --> CORE
    CORE --> ACCOUNT
    CORE --> LOOKUP
    ACCOUNT --> TG
    LOOKUP --> TG
    CORE -- "写入分块" --> RELAY
    VIEW -- "updateMedia 发布中继 key" --> MAIN
    MAIN -- "flux.tasks.create" --> ENGINE
    ENGINE -- "HTTP Range GET" --> RELAY
    ENGINE --> DISK
    RESOLVE -. "匹配 127.0.0.1/media/<key>#fluxdown-telegram=<size>" .-> ENGINE
```

### 数据流说明

1. **页面选择**：`page/pinned.js`（主世界）通过受限 DOM 事件提供 WebK 查看器/置顶媒体标识；`page/locator.js` 在隔离世界提取 `{peer, messageId, mediaId, kind, story}`，`page/telegram.js` 注入按钮并展示状态。
2. **页面到插件**：页面只能调用 `main.js` 暴露的页面 RPC。`main.js` 校验调用方、Telegram 来源、URL、文件名、locator、key、大小和分段；只有桌面端能通过 `syncReceiver` 领取任务、通过 `updateMedia` 发布中继文件（`stopMedia`/`retryMedia`/`workspaceProbe` 同样要求 `caller === "desktop"`）。未完成且非等待链接的任务记录会防抖写入 `flux.storage`（`active-jobs`），供重装/升级后恢复。
3. **桌面到 Rust 服务**：`ui/relay.js` 按平台选择 `bin/telegram-core.exe`（Windows）或 `bin/telegram-core`（Linux），暂存到插件视图数据目录并在 Unix 上设置可执行权限。通过 `workspaceProbe` 验证 `<FluxDown 数据目录>/plugins-work/<编码标识>/` 后，把旧状态迁到其中的 `relay/`，再以 `--state-dir` 启动服务。暂存程序和进程工作目录不放在工作区，避免 Windows 文件锁阻碍卸载。验证失败时服务不会启动，也不会移动或新建凭证；可在「Telegram 推流」重启服务重试。
4. **拉取与中继**：Rust 服务登录 Telegram，解析消息并校验媒体权限，将分块写入 `<save_dir>/.fluxdown-telegram-cache/` 的稀疏缓存，同时通过 `127.0.0.1` 的回环 HTTP 中继提供 `GET`/`HEAD` Range 读取。
5. **FluxDown 落盘**：`main.js` 用 `updateMedia` 创建形如 `http://127.0.0.1:<port>/media/<48hex>#fluxdown-telegram=<size>` 的任务；`resolve.js` 只识别该格式，去掉 fragment 后交给 FluxDown 引擎按 1 MiB 窗口读取并写入最终文件。

## 目录结构

```text
.
├─ manifest.json                 # 插件身份、权限、视图、页面脚本与 resolver 配置
├─ main.js                       # RPC 协调器与授权边界
├─ resolve.js                    # 回环中继 URL resolver
├─ fluxdown-plugin.config.json   # 显式打包资源清单
├─ build.ps1                     # Windows 构建/测试/打包脚本
├─ build.sh                      # Linux 构建/测试/打包脚本
├─ page/                         # Telegram Web 页面脚本
│  ├─ pinned.js                  # 主世界 WebK 媒体桥
│  ├─ locator.js                 # 隔离世界媒体标识提取
│  └─ telegram.js                # 下载按钮、进度面板、轮询与翻译
├─ ui/relay.js                   # GPUI 桌面视图：登录、任务、代理、缓存清理
├─ native/                       # Rust 服务源码与 Cargo 锁定文件
├─ icons/telegram.svg            # 视图图标
├─ .github/workflows/build.yml   # GitHub Actions 自动编译与 Release 发布
├─ AGENTS.md                     # 面向 AI 助手/开发者的工程指南
├─ README.md                     # 本文件：作用、使用、架构与构建说明
└─ LICENSE                       # GPL-3.0 许可证
```

> `bin/`、`dist/`、`native/target/`、`.build/` 和 `*.fxplug` 均为构建产物，已在 `.gitignore` 中忽略。

## 环境要求

- Windows x64 或 Linux x64。
- FluxDown 桌面端（提供 `flux`、GPUI 与插件 SDK）。
- 构建源码需要：稳定版 Rust（edition 2024）、Node.js 20+；Windows 需 MSVC 工具链与 Visual Studio C++ 生成工具，Linux 需 C 编译器/链接器。
- 首次登录需要自己的 Telegram API ID 与 API Hash（在 [my.telegram.org/apps](https://my.telegram.org/apps) 申请）。
- 浏览器需支持并启用 FluxDown 页面脚本。

## 安装与首次使用

1. 安装构建生成的 `.fxplug` 包，或在 FluxDown 中以开发插件方式加载仓库根目录。
2. 批准 `desktop`、`pageScripts`、`tasks` 权限，启用页面脚本，然后刷新 Telegram Web。
3. 在 FluxDown 左侧选择 **Telegram 推流 → 登录 Telegram**。
4. 填写 API ID（1–2147483647 的整数）和 API Hash（32 位十六进制），提交后使用手机 Telegram 的 **设置 → 设备** 扫码；若开启两步验证，再输入密码。
5. 登录成功后，在 Telegram Web 中打开媒体，点击下载按钮；进度面板会显示排队、推流和完成状态。自动定位失败时，按桌面端提示粘贴消息链接（`https://t.me/…`）。

**登录与退出**

- **退出登录** 会撤销 Telegram 服务端会话并删除本机登录文件（同时失效进行中的 DC 池写入）。较早的 Telethon 会话需在 Telegram 的“设备”页面单独撤销。
- **重置本地登录状态** 需要确认，只删除本机登录文件，之后需重新扫码；它不会撤销 Telegram 服务端设备。
- **凭证存储位置**：会话、DC 授权池、peer 索引和续传索引位于 `<FluxDown 数据目录>/plugins-work/<编码插件标识>/relay/`（例如 `kohirei@telegram-media` → `kohirei_40telegram-media`），请勿分享或提交。首次启动会迁移旧 `plugin-ui/.../telegram-relay/`、其下旧回退目录 `state/` 与 `~/.fluxdown-telegram-relay/` 的状态。不同的旧会话备份到工作区，不覆盖当前凭证；退出登录、重置本地登录或显式卸载会清除备份。
- **登录复用而非重登即清**：点击登录或视图启动检查会话时，若本机会话存在，先恢复并验证授权状态：有效则直接复用，保留 DC 授权池与 peer 缓存；网络超时/代理连接失败只报错、绝不删除会话文件；仅当会话已失效（`AUTH_KEY` 失效或 Telegram 判定未授权）并重新扫码/验证成功、新会话原子写入完成后，才清理旧 DC 池与 peer 缓存。写入会话会递增内部写入门代次，防止旧会话的后台 DC 池写入在新会话落盘后“复活”旧数据。

### 卸载、重装与升级联动

宿主（FluxDown）与插件按各自边界协作，已对照上游宿主源码与本机目录核实：

| 操作 | 宿主行为 | 插件联动表现 |
| --- | --- | --- |
| **重装 / 升级（含原地升级）** | 替换安装目录，保留插件的 KV 存储和工作区 | 登录凭证、DC 池和续传索引保留。未完成任务等待推流服务就绪后重新排队；关联的 FluxDown 任务若已完成，保留原记录，不再下载。 |
| **显式卸载** | 删除安装目录 `plugins/<identity>`（含非 dev 重复副本）、`plugin.<id>.*` 配置键（含 `flux.storage` 中的任务日志和探针令牌）、`auth` 凭据、页面脚本与嗅探缓存，并在卸载流程内同步 `remove_dir_all` 整个 `plugins-work/<编码标识>/`；同时销毁插件 VM 与桌面视图进程 | 会话、DC 池、peer 缓存、中继状态与 `ws-probe` 文件随 `plugins-work/<编码标识>/` 一起被宿主整体删除；任务日志随 KV 清理删除；下次重装后是全新未登录状态（`ws-probe` 重新生成），不会恢复卸载前任务 |

**其他清理与已知宿主边界：**

- **残留回环任务**：恢复前核对原任务状态，下载中或准备中的任务暂不替换；旧任务未完成且不在传输中才移除记录。后台只清理超过 60 秒、带本插件标记、非当前实例已知的待下载、暂停或失败回环任务，并在删除前再次核对状态。清理不删除已下载文件。
- **孤儿 `.part` 缓存清理**：Windows 卸载或强杀时，插件没有机会执行退出清理。启动后每 30 秒，或点击 **下载清理 → 清理缓存** 时，服务扫描已知下载目录，清理修改已满 30 分钟、不在活动任务或索引中的 `stream-<24hex>.part` 常规文件。手动清理还会清除未占用的索引缓存，并报告实际删除数量和大小；近期孤儿分块暂不清除。
- **宿主不清理的部分（需手动处理，插件绝不越权自动删）**：
  - FluxDown 卸载时**保留任务历史行**（仅解除 resolver 绑定）。卸载前残留的未完成任务行在 helper 退出后会失败，或由下次安装后的孤儿扫描清理；也可在 FluxDown 下载列表手动删除。
  - 宿主从不删除 `plugin-ui/<编码标识>/` 目录。新代码已把全部凭证迁出；该目录下 `telegram-relay/` 只剩不含凭证的暂存程序副本 `telegram-core-<sha256前16位>.exe`（旧哈希副本每次启动自动清理，最后一份运行过的副本在卸载后可能留存，可手动删除该 `telegram-relay` 目录）。
  - `<save_dir>/.fluxdown-telegram-cache/` 位于用户下载目录，宿主卸载不会删除它。可在卸载前使用 **下载清理**，或在确定所有相关推流服务都已退出后手动删除残留缓存。
  - **曾经使用过其他插件 identity**（例如旧包 `local@telegram-media`）遗留的 `plugin-ui/<旧编码>/telegram-relay/` 或 `plugins-work/<旧编码>/` 不属于当前 identity，插件不会跨身份删除，避免误删；若本机存在此类旧目录（里面可能还有旧版留下的 `account-rust.json`），请手动删除对应旧目录。

## 代理规则

桌面视图在账号操作前、以及新下载批次开始时向 FluxDown 查询 `https://web.telegram.org/` 的出口路由（同一批并发任务共享同一次查询，活动批次未结束前后续入队的下载复用该批次出口）：

- 支持直连、HTTP CONNECT、SOCKS4、SOCKS5。
- 拒绝未解析的路由、PAC、HTTPS 代理和带凭据的代理。
- 不会静默回退到其他线路；无法确定出口时会在桌面端报错。代理失败绝不会触发浏览器直接下载。
- 有下载任务进行中时传输保持原出口不变，新路由在传输全部结束后的下一批次生效。

## 缓存与清理

- 新任务缓存目录为 FluxDown 默认下载目录下的 `.fluxdown-telegram-cache`。
- 未完成的稀疏分块可保留 30 分钟；同一登录下重试或升级恢复同一媒体可复用已下载分块（续传索引持久化在 `stateDir/relay-state.json`）。取消任务会丢弃活动分块；宿主硬杀遗留的无主分块满 30 分钟后自动清扫。
- 在 **Telegram 推流** 的 **下载清理** 面板可查看缓存文件数、已缓存字节数和可回收空间，并执行：
  - **清理缓存**：清理所有目录中未被占用的续传缓存（失败任务重试时会重新下载）。
  - **清除已结束记录**：清除已完成、失败和已中止的推流记录，保留 FluxDown 任务、缓存与已下载文件。
- 每个任务卡片支持取消、重试与移除；移除任务会同时清理对应缓存，但不会删除已下载文件。
- 推流任务列表始终显示当前传输；其他任务每页最多 50 条，可翻页中止排队任务、重试失败任务或删除记录。

## 从源码构建

支持 Windows x64 与 Linux x64。**Linux（默认 CI 平台）**：

```bash
bash ./build.sh
```

**Windows（PowerShell）**：

```powershell
.\build.ps1
```

两个脚本都会依次执行：

1. `cargo test --locked --release --manifest-path native/Cargo.toml --target-dir native/target`
2. `cargo build --locked --release ...`
3. 复制 Rust 可执行文件到 `bin/`：Linux 为 `bin/telegram-core`，Windows 为 `bin/telegram-core.exe`
4. `npx --yes fluxdown-plugin-sdk pack` 并重命名为根目录 `telegram-media-<version>.fxplug`（同时生成 `dist/`）
5. `npx --yes fluxdown-plugin-sdk validate`

Windows 下若 PATH 中没有 `cargo.exe`，`build.ps1` 会回退到仓库内 `.build/` 的便携 Rust 工具链。常用单项命令：

```bash
cargo test --locked --manifest-path native/Cargo.toml
cargo fmt --manifest-path native/Cargo.toml
node --check main.js; node --check resolve.js
npx fluxdown-plugin-sdk dev   # 需先构建匹配的 bin/telegram-core 或 bin/telegram-core.exe
```

修改源码后请编辑根目录文件并重新打包，不要直接编辑 `dist/`。桌面视图按 `process.platform` 选择 `bin/telegram-core.exe`（Windows）或 `bin/telegram-core`（Linux），暂存到数据目录并在 Unix 上设置可执行权限。版本号位于 `manifest.json`、`native/Cargo.toml` 与 `native/Cargo.lock` 的 `telegram-core` 条目，三处必须保持一致，否则 `--locked` 构建失败。

## 持续集成与发布

仓库包含 GitHub Actions 工作流 `.github/workflows/build.yml`：

- 推送到 `main`、提交 Pull Request 或手动触发时，默认在 `ubuntu-latest` 上运行 `bash ./build.sh`：Rust 测试、构建 Linux helper、打包并校验插件，上传 `fluxdown-plugin` 构建产物（`*.fxplug`）。
- 推送 `v*` 标签（例如 `v1.0.0`）时，额外创建或更新对应 GitHub Release 并上传 `.fxplug` 成果文件。
- 发布流程遵循 [FluxDown 插件发布规范](https://fluxdown.zerx.dev/docs/zh/contributing/plugins/)：标签必须与 `manifest.json` 版本一致（`v<version>`），工作流确认只有一个 `.fxplug`，Release 非草稿、非预发布且标记为 Latest，并只保留一个 `.fxplug` 附件。
- Windows 构建仍可通过本地 `.\build.ps1` 完成；CI 默认平台为 Linux。
- 发布新版本时同步更新 `manifest.json`、`native/Cargo.toml`、`native/Cargo.lock` 的版本号，提交推送后推送同名标签即可。

## 测试与验证

- Rust 侧包含 56 个内联测试（7 个 `#[cfg(test)]` 模块），覆盖分块调度与续传、错误分类、链接与媒体权限策略与 PeerIndex 缓存代次保护、账号/DC 连接池共享与写入代次保护、替换会话原子写入与旧池清理顺序、`--state-dir` 参数解析、无主分块 TTL 清扫、对冲/重试/取消、代理握手转发（含 CONNECT 响应后随附隧道字节）以及回环 HTTP 与缓存生命周期。
- 项目没有 JS 自动化测试、lint 脚本或覆盖率阈值；`npx fluxdown-plugin-sdk validate` 是打包校验门禁，JS 层与真实 Telegram 路径需在 FluxDown 和 Telegram Web 中手动验证。
- 手动验证重点：直链与 blob/虚拟 URL 下载；WebA/WebK 查看器、故事与置顶媒体；交接后关闭页面仍继续下载；字节/范围完整性、进度、取消/重试清理；受限频道/群组媒体走桌面消息查找，而受保护私聊、受限故事和阅后即焚媒体保持拦截；登录、代理、消息链接提示、日志与失败代理不触发浏览器下载。

更完整的工程约定与 QA 清单见 [AGENTS.md](AGENTS.md)。

## 许可证与致谢

- 本项目采用 [GPL-3.0-only](LICENSE) 许可证。
- 页面脚本改编自 Nestor Qin 的 [Telegram Media Downloader](https://github.com/Neet-Nestor/Telegram-Media-Downloader) 2.0（GPL-3.0）；请保留 `page/pinned.js` 与 `page/telegram.js` 中的署名与许可证声明。
- FluxDown 插件开发参考：[FluxDown 插件概览](https://fluxdown.com/docs/zh/plugins/overview/)、[页面脚本指南](https://fluxdown.com/docs/zh/plugins/page-scripts-guide/)、[插件 SDK CLI](https://fluxdown.com/docs/zh/plugins/sdk/)。
