# Roadmap

## 当前阶段

侧边栏视觉与信息层级重构，完善圆弧连线、Agent 状态动效与当前会话标题。

## 已完成

- 品牌区弧线上的两个青色光点已从左侧移至曲线 47％、53％ 位置，保持间距并关于曲线中点对称。侧边栏 65 项测试、格式和差异检查通过，真实桌面观感待确认。
- 已参考截图重绘侧边栏品牌区弧线：22px 高度内叠加主轨道与两条暗色辅助轨道，两端渐隐；沿主轨道分布细小节点，并加入两个带浅色亮芯与多层柔光的高亮节点。轨道与光点颜色从当前主题派生，随侧边栏宽度自适应；侧边栏 65 项测试、格式和差异检查通过，真实桌面观感待确认。
- 侧边栏 `xview` 下方已从版本号改为品牌副标题，复用现有国际化文案，中文精确显示「All In One 终端工作台」。侧边栏与国际化共 73 项测试、格式和差异检查通过。
- 已将侧边栏树连线由色块与边框拼接改为项目卡片级连续路径：使用约 8px 相切圆弧，按会话实际高度对齐头像中心，并统一 `Files & Diff` 圆点与树干位置；公共树干只绘制一次。运行分支使用主题强调色柔光与约 1.5 秒一轮的流光，光段加长至 40px、柔光加宽至 10px，并加入浅色亮芯、整条运行连线与头像连接点的呼吸亮起；等待分支使用主题警告色常亮，完成／空闲／休眠恢复灰线。每个窗口共用一个单次定时器，约 24fps 按需刷新，仅在运行节点可见且窗口活跃时续帧。侧边栏 65 项测试（含圆弧连续性、混合行高头像对齐与动画续帧条件回归）、格式和差异检查通过；初版主程序编译检查通过，真实桌面观感与 GPU 开销待确认，未重新打包 DMG／ZIP。
- 已修复一期侧边栏卡片内容纵向裁切与对比度问题：为卡片容器、`Files & Diff` 行、会话列表体与顶部统计行补齐 `.flex_shrink_0()`，避免 `overflow_hidden` 卡片在滚动画布溢出时被 Taffy 纵向压缩裁切；同步改用 `resting_ink` 提升分支胶囊在深色主题下的对比度，并将普通 Shell 头像改为柔和前景色。侧边栏 62 项（含新增溢出防裁切 GPUI 回归测试）与国际化 8 项测试、`cargo fmt` 和 `git diff --check` 通过；真实桌面窗口视觉效果待确认。
- 已按参考图完成一期侧边栏视觉重构：项目分组升级为独立圆角卡片容器，头部右侧常驻圆形「新建会话」与「置顶」图标按钮，卡片内新增可点击跳转 Diff 的 `Files & Diff` 摘要行；会话项采用圆角树状连接线、圆形头像容器、两行紧凑排版（标题 + 相对时间、状态圆点 + 状态文字 + 模型／Agent 名）与圆角高亮选中框；顶部 Brand 区加入版本号与弧形微光分割线，统计条改为左右对齐（「当前项目 + 徽章」／「N 会话」），底部状态栏补充活跃运行中计数。侧边栏 61 项与国际化 8 项测试、`cargo fmt` 和 `git diff --check` 通过；顶部通栏与 Dashboard／Matrix 视图按计划留待二期；真实桌面窗口视觉效果待确认。
- 已将 Antigravity 图标替换为官方全彩标识：素材取自官方 press 页面的 `icon-full-color` SVG／PNG。侧边栏优先绘制 540px PNG（新增 `CLIAgent::colour_icon_path`），标签条、设置页与托盘保留 SVG 单色剪影，与其他 Agent 流程一致。资源注册、托盘渲染与侧边栏相关 68 项测试、`cli_agent` 60 项测试、`cargo fmt --check` 与 `git diff --check` 通过；桌面侧边栏的实际显示效果待确认。
- 已重新构建并打包包含非 Git 目录自动分组的 Apple Silicon DMG 与 updater ZIP，输出到 `dist/local-20261119-205505/`，保留旧产物。DMG CRC、ZIP 完整性、只读挂载入口、ad-hoc 签名、三个 thin arm64 可执行文件及其与本次 release 的 UUID 比对均通过；验证挂载已卸载，真实桌面效果待确认。
- 侧边栏自动分组已支持非 Git 目录：确认无仓库后按当前完整路径分组，标题使用目录名、重名时补充父目录；切换目录后更新归属，保留 Git 仓库根目录、SSH 主机和手动固定分组规则。复用现有路径分组的固定、新建终端、折叠和会话保存逻辑，无新增配置或协议类型。核心分组 24 项、侧边栏 60 项测试及编译、格式、差异检查通过；真实桌面效果待确认。
- 已移除长提示符后的输入区提前换行阈值：空输入光标紧跟提示符，输入填满当前行后自然折行；保留右边界处理，并覆盖跨行点击、宽字符与输入法预编辑布局。终端 view 130 项测试、格式与差异检查通过，真实桌面视觉效果待确认。
- 已接入 Codex、Claude Code 和 OpenCode 当前会话名称：按宿主机器、Agent 类型与完整会话 ID 定向读取，不受历史列表最近 500 项限制；每 5 秒后台刷新，支持标题延迟生成、重命名和旧查询结果隔离。侧边栏优先保留 tty7 手动命名，其次显示 Agent 标题或首条用户消息摘要，无标题时回退工作目录，不再将这三个 Agent 的终端状态串当作任务名称；其他 Agent 保持原有标题逻辑。相关 94 项测试、主程序与远程 server 编译检查、格式和差异检查通过；真实桌面与 SSH 联调待确认。
- 已基于本轮侧边栏样式重构重新打包 Apple Silicon DMG 与 updater ZIP，包内主程序 UUID 与本次 release 构建一致，新文案 `当前项目 {projects} · 会话 {sessions}` 已编入；桌面视觉确认仍待进行。
- 参考新截图调整侧边栏现有列表：标题显示项目数与会话数，分组名移除方括号、固定图标移到右侧，Shell 与 Agent 统一双层会话行，本地会话采用透明品牌图标，调整分组行高、树连接线、选中背景和左侧强调线。侧边栏 56 项测试（含 180／248／420px 宽度布局回归）、国际化 8 项测试、格式检查和差异检查通过；最新构建的桌面视觉效果待确认。
- 已移除左侧边栏搜索框及其布局占位，任务列表直接接在品牌区下方。侧边栏 55 项测试、格式检查和差异检查通过，桌面视觉效果待确认。
- 侧边栏中文品牌副标题从「终端工作台」改为「All in One终端工作台」。国际化 8 项测试、格式检查和差异检查通过。
- 侧边栏分组名字号从 13px 增大到 14px，名称及方括号的宽度测量同步使用新字号，保留高亮粗体显示。侧边栏 51 项测试及格式检查通过，桌面视觉效果待确认。
- 已修复侧边栏分组 Git 分支图标漏设颜色：SVG 显式设置主题 `danger` 色，避免 GPUI 因图标自身颜色为空而跳过绘制。侧边栏 51 项测试、Git 图标资源测试及格式检查通过，桌面视觉效果待确认。
- 侧边栏任务分组名改用完整主题强调色 `success` 和粗体 `BOLD`，文字宽度测量同步使用粗体，保证长名称截断与分支间距一致。侧边栏 51 项测试及格式检查通过，桌面视觉效果待确认。
- 参考侧边栏截图调整展示：xview 品牌区居中放大，任务列表增加「当前任务」计数和分隔线；Agent 会话采用「图标、名称、状态」与任务摘要两层布局，无任务标题时回退到工作目录；树连接线对齐 Agent 标题并连接摘要，选中行增加左侧强调线，仓库分组统一显示展开箭头与 Git 分支徽标。已通过侧边栏 51 项测试、格式检查和编译检查，桌面视觉效果待确认。
- 侧边栏分组行移除 Git Diff 计数及其点击入口、折叠会话数量，只保留分组名和 Git 分支；分支紧跟名称，间距按当前字体两个空格的宽度计算，保留文件夹图标与方括号。侧边栏 50 项测试通过，桌面视觉效果待确认。
- 侧边栏分组行统一增加文件夹图标，分组名显示为 `[名称]`；宽度计算预留图标、间距和方括号，长名称截断时保留两侧括号，重命名仍编辑原始名称。侧边栏 50 项测试通过，桌面视觉效果待确认。
- 已解决当前 `feat/own` 合并 `main`（`cd640388`）的两个冲突：保留当前分支的 MiniMax Code／Command Code Hook 能力与侧边栏修改，同时合入 main 的新 Agent、远程安装测试及进程 CPU／内存信息列；补齐合并后 `CLIAgent::ALL`、AgentEvent 测试字段和俄文翻译覆盖。已通过 `cargo fmt --check`、`cargo test -p tty7-core --lib agent_hooks`（71 项）、`cargo test -p tty7 'ui::tab_sidebar::'`（50 项）和 `cargo check -p tty7`。
- 已将 `main`（`ef20382`）合并到当前 `feat/own`：保留当前分支 sidebar 品牌区、树连接线、底部 workspace 入口、颜色布局与选中态阶梯，同时合入 main 的移动端／网关模块、可访问性标注、主题可读性修正及其他新增功能；已解决 `src/ui/presets.rs` 与 `src/ui/tab_sidebar.rs` 冲突。
- 已将 main（`4b1336b`）合并到 `feat/tmp`：处理 `agent_hooks.rs`、`terminal/view.rs` 和 `ui/file_tree.rs` 冲突，保留当前分支侧边栏布局、分组与拖拽改动，同时合入 main 的用户提问状态、Agent 完成状态过滤、右键选中和远程文件拖拽功能。
- 已将 `main`（`d0e42fa`）合并到 `feat/tmp`：接入 Search Everywhere、v4 UI、固定分组、快捷启动、新 Agent 与终端改进；冲突处理中保留 xview 品牌区、底部 workspace 入口、Command Code／MiniMax Code 识别、恢复、Hook 和三语设置搜索。
- 已解决 `feat/tmp` 合并 `main` 的冲突：保留当前分支的侧边栏视觉、Command Code、MiniMax Code 与 SSH 认证修复，同时合入 main 的 CodeBuddy、Cursor CLI、独立设置窗口、远程终端分片解析、Windows portable mode 等新改动。
- 已将 `main`（`33d7da6`）最新提交合并到 `feat/tmp`：保留当前分支侧边栏品牌区、树连接线、底部 workspace 入口和颜色布局，同时合入 main 的 Qoder CN CLI、侧边栏 pin 图标、空白区新建菜单、分组间距、编辑器菜单、GitHub 多账号和其他 UI 改动。
- 远程 server 下载源已切换为 `https://github.com/ttbug/tty7/releases/download`，同步更新正式版、nightly 与校验文件下载地址断言；目标仓库发布资产和真实 SSH 安装仍待确认。
- 已创建项目级开发约定并明确 UI 修改与验证规则。
- 侧边栏改动已通过 `cargo fmt --check` 和 `git diff --check`。
- 侧边栏改动已通过 `cargo build` 完整编译验证。
- workspace 创建与切换入口已从侧边栏顶部移到底部固定区域，任务树保持独立滚动，并继续复用现有切换面板及其新建入口。
- 当前 v4 侧边栏在分组标题与会话行之间加入 L 型树连接线；会话继续保持当前单行／双行 Git 信息布局，不恢复旧的 Agent 双层结构。
- 分组标题及其分支信息字号调整为 13px；会话行 Git 元信息继续保持 11.5px，避免整列会话文字同步放大。
- 分组名称使用青色 `added_ink`，分组标题中的 Git 分支与变更计数使用主题红色 `danger`；会话行其他颜色保持不变。
- 分组 Git Diff 中的新增行数 `+N` 单独使用青色 `added_ink`，删除行数 `−N` 继续使用红色 `danger`。
- 侧边栏品牌区标题文字已从 tty7 改为 xview，仅改品牌区渲染文案，未动测试 fixture 与注释。
- 侧边栏分组标题（当前任务、Repo、Scratch 共用）文字与文件夹图标从 12px 调大到 13px，向 Agent 名称的 14px 靠近一档。
- 侧边栏分组标题文字颜色从 muted 灰改为 Git Diff 新增色 added_ink（青色），文件夹图标与 hover 变色行为保持不变。
- 已集成 Command Code 终端 agent：新增 `CLIAgent::CommandCode`（aliases `cmdc`/`command-code`/`commandcode`，slug `command-code`），resume/fork 按 `command-code --resume {id}` 及 `--fork-session` 生成，`--no-session` 视为免持久化；hooks 走 Claude 式 JSON map 写入 `~/.commandcode/settings.json`，注册 SessionStart/PreToolUse/PostToolUse/Stop 四个官方支持事件；图标沿用 bot.svg 兜底，accent 取文档站品牌黄 0xFAD000。
- 已复查 Command Code 集成：hook 写入形状与官方 schema 逐字段一致（外层 hooks 数组 + {type, command}，SessionStart/Stop 省略 matcher）；全部枚举引用点数据驱动无漏改；修复图标对比度——品牌黄圆盘配黑色 glyph（icon_rgb 0x000000），避免白色 glyph 在黄色背景上看不清。
- 已修复 Command Code 侧边栏双层会话行：无终端会话标题时，TabLabel::Agent 不再被当成第二行标题重复渲染；Agent 名称保留在第一行，第二行回退到工作目录，避免 Agent 名称与会话标题混在一起。
- 已修复 Command Code 状态在首轮结束后始终停留“已完成”：其无 UserPromptSubmit hook，工具型回合使用 PreToolUse 映射 prompt-submit，在首次执行工具前切回“进行中”，PostToolUse 记录活动，Stop 结束回合。
- 已修复 Command Code 进程识别与纯文本回合：移除会误识别 Windows `cmd.exe` 的通用 `cmd` alias，补充 npm 包实际提供的 `commandcode` alias；每个 Command Code Stop hook 计为一个完成回合，UI 同时比较 status 与 turns，使连续纯文本回合即使保持 Done 状态也能产生完成计数、未读标记和通知，其他 Agent 仍保留重复 Stop 去重。
- 已确认 Command Code 英文会话名称来自其自身 `.meta.json` 自动标题，tty7 原样显示以保持与 `/resume` 和 `/rename` 一致；中文标题可在 Command Code 内执行 `/rename 中文标题`。
- Command Code 侧边栏图标已从 bot.svg 兜底改为专属图标 command-code.svg：200×200 源图归一化为 24×24 透明背景描边图形（去掉纯黑背景矩形，避免 mask 渲染整面填充），在 `Assets::agent_icon` 注册嵌入，`icon_path()` 离开 fallback 组，fallback 断言列表同步移除 command-code；像素级效果仍待启动桌面窗口确认。
- 已加入 MiniMax Code 第一阶段侧边栏支持：新增 `CLIAgent::MiniMaxCode`，精确识别 `mcode`、运行时进程名 `minimax-code` 及官方 `node .../@minimax-ai/code/cli.js`、源码 `node .../minimax-code/dist/cli.js` 入口；Resume 使用公开的 `mcode --session {id}`，不提供未经官方 CLI 公开的 Fork；新增 cyan/black 终端气泡图标及识别、Resume、Windows 路径回归测试。
- 已加入并修复 MiniMax Code 第二阶段 Plugin Hook 支持：新增 `HookAgent::MiniMaxCode`，按官方多文件 Plugin 结构在 `~/.minimax/plugins/tty7-agent-hooks/` 生成 manifest、Hook JSON 和 PNG 图标；支持 `MINIMAX_DATA_DIR`／`MAVIS_DATA_DIR` 本地覆盖、远程 home 路径、SessionStart/UserPromptSubmit/PermissionRequest/PostToolUse/Stop/SessionEnd 状态事件，以及外部内容冲突保护、全插件路径链符号链接保护、自有部分包恢复和 manifest 临时发布；官方 Hook 运行时的环境变量白名单不会阻断 MiniMax 事件，Node `cli.js` 入口 Resume 会保留启动参数；Settings 搜索索引同步补齐 Command Code 与 MiniMax Code 的中英文日文条目。
- 已修复 MiniMax Hook 的三类边界问题：`LocalHost::stat` 保留悬空符号链接信息，避免路径保护把它当成不存在；hooks、icon、manifest 均先写临时文件再发布，并用自有标记恢复远程截断文件；无 `TTY7` 环境变量时仅允许祖先进程链包含 tty7 宿主进程的 MiniMax Hook 发出状态事件。
- 已修复 MiniMax 本地发布的第二层临时文件问题：发布流程直接写入受管理的 staging path，避免 `config::write_atomic` 再创建不可恢复的临时文件；hooks、icon、manifest 的局部写入失败均有回归测试覆盖。
- 已修复远程工作区 RSA SSH 认证兼容性：公钥认证优先尝试 `rsa-sha2-512`，服务端拒绝后回退 `rsa-sha2-256`，覆盖文件密钥和 SSH Agent；Apple Silicon DMG 已重新打包并通过镜像、签名、版本与架构校验。
- 已实现首次远程认证的来源工作区回退；现有测试覆盖来源记录，真实密码／短信验证码弹窗显示仍待验证。
- 已调整 SSH 认证弹窗绘制顺序，使其位于连接面板和命令面板之上；重新构建并生成 `authfix` Apple Silicon DMG 与 updater ZIP，包内主程序 UUID 已与最新 release 构建一致。

## 进行中

- Agent 当前会话标题的真实桌面与 SSH 联调待确认；本轮未重新打包 DMG／ZIP。远程定向读取通过兼容的可选请求字段接入；旧 server 忽略该字段时仍按完整 ID 过滤结果，但受其历史列表数量限制。普通 SSH／WSL Shell 内的嵌套远程会话不借用宿主机标题，暂回退工作目录。
- 认证弹窗回归：旧交付包曾因构建与打包并行而包含旧版主程序；现已重新构建并确认 `authfix` 包内主程序 UUID 为 `A20FA225-3EBA-3491-B266-63EDD990355C`，与最新 release 产物一致。真实密码／短信验证码服务器端到端显示仍待确认。
- MiniMax Hook 三项补充修复已通过代码级验证：识别 `tty7-server-c{control}p{protocol}` 远程宿主；祖先进程解析保留带空格的路径；首次临时写入为空或标记未完整时按预期内容的字节前缀恢复，且不据此认领其他文件。真实 `mcode` 运行时端到端验证仍待完成。

- 已按参考图调整品牌区、任务标题、Agent 会话双层布局、树连接线和选中态，等待启动最新构建进行桌面视觉检查；本次桌面工具未成功返回截图。
- 已保留折叠、拖拽排序、关闭、右键菜单、Git Diff 和缩放行为。

## 待办

- 启动桌面应用进行侧边栏视觉检查。
- 参考图中「最近任务」的历史会话数据接入范围待确认；本轮仅调整现有列表样式，未添加历史任务分区或示例时间。

## 阻塞

- 无。

## 最近验证

- 2026-11-30 品牌区双光点居中：`cargo test --bin tty7-app --offline -- ui::tab_sidebar::`（65 passed）、`cargo fmt --check` 和 `git diff --check` 通过；未进行真实桌面视觉确认，未重新打包 DMG／ZIP。
- 2026-11-30 18:18 品牌区多层轨道弧线的 Apple Silicon DMG／ZIP：`cargo build --release --locked --target aarch64-apple-darwin`（7m44s，仅既有 `download_file` 未使用警告）与 `cargo build --release --locked --features updater --bin tty7-updater --target aarch64-apple-darwin` 通过；`bash .github/scripts/bundle-macos.sh aarch64-apple-darwin arm64`（hdiutil 沙箱外执行）生成 `dist/tty7-26.10.0-macos-arm64.dmg`（38585369 bytes，SHA-256 `6fdcdf46d1a33ef76fdbbc031301c5fea21667656839fd5f51b84a857df22234`）与同目录 ZIP（33634313 bytes，SHA-256 `e67725fde16b2f045a14b8609280731e7a85eb47566dd47c24db1c20c21c5799`）。DMG CRC VALID、ZIP 完整性、只读挂载含 `tty7.app` 与 `/Applications` 入口、`CFBundleShortVersionString=26.10.0`、三个 thin arm64 可执行文件、ad-hoc `codesign --verify --deep --strict` 及包内／release `dwarfdump` UUID 比对（tty7-app `0CDFD7F4-13B5-3BF6-AF7D-DF65C9F0855C`、tty7 `073A9F39-FDF9-353C-8182-069B392E6F83`、tty7-updater `40728CE2-0C11-3B30-BBDD-BA3D6F9C7F2E`）均通过；旧 `dist/` 备份至 `.tmp/dmg-build/prev-dist-20261130-180939/`；未进行 Developer ID 签名或公证，未启动桌面窗口做视觉确认。
- 2026-11-30 18:07 品牌区多层轨道弧线：使用两个相切的二次曲线半弧分别实现两端渐隐，新增辅助轨道、轨道小点与双高亮光点，绘制高度从 12px 增至 22px。`cargo test --bin tty7-app --offline -- ui::tab_sidebar::`（65 passed）、`cargo fmt --check` 和 `git diff --check` 通过；未启动真实桌面窗口做截图比对，未重新打包。
- 2026-11-30 18:03 侧边栏品牌副标题：版本号渲染改为 `SidebarProductTagline`，中文调整为「All In One 终端工作台」。`cargo test --bin tty7-app --offline -- ui::tab_sidebar:: ui::i18n::`（73 passed）、`cargo fmt --check` 和 `git diff --check` 通过；未重新打包。
- 2026-11-30 18:01 侧边栏脉冲增强：光段从 20px 加长至 40px，柔光宽度从 6px 增至 10px，增加浅色亮芯和运行连线／头像连接点呼吸光，周期从 1.8 秒缩短至 1.5 秒。`cargo test --bin tty7-app --offline -- ui::tab_sidebar::`（65 passed）、`cargo fmt --check` 和 `git diff --check` 通过，沿用可见性与窗口活跃状态的续帧控制；未进行真实桌面视觉核验或重新打包。
- 2026-11-30 17:57 侧边栏连续圆弧与状态流光的 Apple Silicon DMG／ZIP：`cargo build --release --locked --target aarch64-apple-darwin`（7m40s，仅既有 `download_file` 未使用警告）与 `cargo build --release --locked --features updater --bin tty7-updater --target aarch64-apple-darwin` 通过；`bash .github/scripts/bundle-macos.sh aarch64-apple-darwin arm64`（hdiutil 沙箱外执行）生成 `dist/tty7-26.10.0-macos-arm64.dmg`（38581929 bytes，SHA-256 `2c8309c62f12940ee849a31ab5f927b3caef10be47d9cfca74214cadea12bce9`）与同目录 ZIP（33633130 bytes，SHA-256 `64a61ea53b1084b19e3ee7f230f90456bde98fed3420ddf6a83e72d8e0054315`）。DMG CRC VALID、ZIP 完整性、只读挂载含 `tty7.app` 与 `/Applications` 入口、`CFBundleShortVersionString=26.10.0`、三个 thin arm64 可执行文件、ad-hoc `codesign --verify --deep --strict` 及包内／release `dwarfdump` UUID 比对（tty7-app `EB8694D4-4180-3F20-86D7-E31488FB9955`、tty7 `073A9F39-FDF9-353C-8182-069B392E6F83`、tty7-updater `40728CE2-0C11-3B30-BBDD-BA3D6F9C7F2E`）均通过；旧 `dist/` 备份至 `.tmp/dmg-build/prev-dist-20261130-174815/`；未进行 Developer ID 签名或公证，未启动桌面窗口做视觉确认。
- 2026-11-30 17:46 侧边栏连续圆弧与状态流光：`cargo test --bin tty7-app --offline -- ui::tab_sidebar::`（65 passed）通过；新增回归覆盖圆弧两端切线与光段等速移动、180／248／420px 宽度下 54／70px 会话行的头像中心对齐，以及可见运行态才续帧、完成后停止续帧、屏外节点与非活跃窗口不启动动画。`cargo check --bin tty7-app --offline`、`cargo fmt --check` 与 `git diff --check` 通过，仅有既有 `download_file` 未使用、测试链接器 unwind 与依赖未来兼容性提示；未启动真实桌面窗口核验观感或测量 GPU 开销，未重新打包。
- 2026-11-30 17:24 侧边栏卡片防压缩与对比度修复的 Apple Silicon DMG／ZIP：`cargo build --release --locked --target aarch64-apple-darwin`（7m40s，仅既有 `download_file` 未使用警告）与 `cargo build --release --locked --features updater --bin tty7-updater --target aarch64-apple-darwin` 通过；`bash .github/scripts/bundle-macos.sh aarch64-apple-darwin arm64`（hdiutil 沙箱外执行）生成 `dist/tty7-26.10.0-macos-arm64.dmg`（38553369 bytes，SHA-256 `c7a44f775cee268d6245e732afeb403e34dd60bf143069f95e7c1a324648dbe0`）与同目录 ZIP（33621048 bytes，SHA-256 `90e9c6c07509845b15b63b49fe6f11dd09cf536de105f5bba43193e6fa941972`）。DMG CRC VALID、ZIP 完整性、只读挂载含 `tty7.app` 与 `/Applications` 入口、`CFBundleShortVersionString=26.10.0`、三个 thin arm64 可执行文件、ad-hoc `codesign --verify --deep --strict` 及包内／release `dwarfdump` UUID 比对（tty7-app `AD16192C-AFD6-35FE-86EF-D9A959381BD8`、tty7 `073A9F39-FDF9-353C-8182-069B392E6F83`、tty7-updater `40728CE2-0C11-3B30-BBDD-BA3D6F9C7F2E`）均通过；旧 `dist/` 备份至 `.tmp/dmg-build/prev-dist-20261130-171422/`；未进行 Developer ID 签名或公证，未启动桌面窗口做视觉确认。
- 2026-11-30 17:12 一期侧边栏卡片防压缩与对比度修复：`cargo test --bin tty7-app -- ui::tab_sidebar:: ui::i18n::`（70 passed，含新增 GPUI 回归测试 `project_cards_do_not_shrink_or_clip_rows_in_scroll_viewport` 验证 6 张卡片 12 个会话行在 460px 矮视口下不被压缩裁切）、`cargo fmt` 与 `git diff --check` 通过；未启动桌面窗口做真实截图核验，尚未重新打包 DMG／ZIP。
- 2026-11-30 17:01 一期侧边栏卡片化重构的 Apple Silicon DMG／ZIP：`cargo build --release --locked --target aarch64-apple-darwin`（7m58s，仅既有 `download_file` 未使用警告）与 `cargo build --release --locked --features updater --bin tty7-updater --target aarch64-apple-darwin` 通过；`bash .github/scripts/bundle-macos.sh aarch64-apple-darwin arm64`（hdiutil 沙箱外执行）生成 `dist/tty7-26.10.0-macos-arm64.dmg`（38552472 bytes，SHA-256 `a28eb7442f7c4b74d3ad94747a77c3ba244e5bd8fea68aa1960e6a0b4a0c0bd9`）与同目录 ZIP（33621199 bytes，SHA-256 `8e0c9cd5674fa06c0e9685dc460a6a94127c6005cb7617b778ce59cc3130e485`）。DMG CRC VALID、ZIP 完整性、只读挂载含 `tty7.app` 与 `/Applications` 入口、`CFBundleShortVersionString=26.10.0`、三个 thin arm64 可执行文件、ad-hoc `codesign --verify --deep --strict` 及包内／release `dwarfdump` UUID 比对（tty7-app `4B5C0713-7F53-3F13-A658-99D41DE2A1E5`、tty7 `073A9F39-FDF9-353C-8182-069B392E6F83`、tty7-updater `40728CE2-0C11-3B30-BBDD-BA3D6F9C7F2E`）均通过；旧 `dist/` 备份至 `.tmp/dmg-build/prev-dist-20261130-165030/`；未进行 Developer ID 签名或公证，未启动桌面窗口做视觉确认。
- 2026-11-30 16:42 一期侧边栏卡片化重构：`cargo test --bin tty7-app -- ui::tab_sidebar:: ui::i18n::`（69 passed，含新增 `relative_age_formats_recent_minutes_hours_days_and_clock_skew` 回归测试与 180／248／420px 窄宽布局测试）、`cargo fmt` 与 `git diff --check` 通过；未启动桌面窗口做真实截图核验。
- 2026-11-25 Antigravity 官方全彩图标：`cargo test -p tty7-core --lib --offline -- cli_agent`（60 passed）、`cargo test -p tty7 --bin tty7-app --offline -- ui::assets:: ui::tray::icon ui::tab_sidebar::`（68 passed，含 `every_agent_icon_resolves` 与托盘 SVG 渲染测试）、`cargo fmt --check` 和 `git diff --check` 通过；未启动桌面窗口做视觉确认。
- 2026-11-19 非 Git 目录分组版打包：`cargo build --release --locked --offline --target aarch64-apple-darwin`（5m38s）及 updater 构建（5.95s）通过；现有脚本以 `TTY7_BUNDLE_ONLY=1` 在全新独立目录生成应用，再生成 ZIP 与 DMG，未清理旧产物及本轮 staging。产物 `dist/local-20261119-205505/tty7-26.10.0-macos-arm64.dmg`（38379959 bytes，SHA-256 `9e826843e8b4586d421f9f7dfd1bc6806186292acf8d09c876b3a03a4c8004dd`）与同目录 ZIP（33541007 bytes，SHA-256 `f00e06f40961f05c5f4ce6f6853419d2176024a14f64c35c0ae1fc766a014d77`）。DMG CRC VALID、ZIP 完整性、只读挂载中的应用及 `/Applications` 入口、版本 26.10.0、严格签名校验及 arm64 架构均通过；包内／release UUID 一致：主程序 `31CD791C-A00A-3163-A2F4-C9D5F9C70D4B`、CLI `F0BAAA8E-7938-3E25-A611-CF87996314A6`、updater `AFDF42DE-6081-38DF-A224-0D93391D2F08`。镜像设备操作获授权后在沙箱外执行，验证挂载已卸载；采用 ad-hoc 签名，未做 Developer ID 签名或公证，未启动真实桌面验证。
- 2026-11-19 非 Git 目录自动分组：`cargo test -p tty7-core --lib core::group_key:: --offline`（24 passed）、`cargo test -p tty7 --bin tty7-app 'ui::tab_sidebar::' --offline --no-fail-fast`（60 passed）、`cargo check -p tty7 --offline`、`cargo fmt --check` 和 `git diff --check` 通过。覆盖同目录合并、同名路径区分、目录切换与 Git 探测等待、固定分组保留、组内新建、固定及会话提示保存；仅有既有未使用函数、linker unwind 与依赖未来兼容性警告。未重新打包 DMG／ZIP，未进行真实桌面验证。
- 2026-11-19 Agent 当前会话标题提交前复核：`cargo test -p tty7 --bin tty7-app --offline -- terminal::agent_title:: ui::tab_sidebar::`（61 passed）、`cargo test -p tty7-core --lib --offline -- core::agent_history::`（27 passed）、`cargo fmt --check` 与 `git diff --cached --check` 通过；真实桌面与 SSH 联调仍待确认。
- 2026-11-19 输入区自然折行：先以长提示符回归测试复现提前换行失败，再修复布局；`cargo test -p tty7 --bin tty7-app --offline -- terminal::view::tests::`（130 passed）、`cargo fmt --check`、`git diff --check` 通过。编译有既有 linker unwind 大小与依赖未来兼容性警告；未重新打包或进行真实桌面验证。
- 2026-11-19 Agent 当前会话标题：先用 `codex_status_title_is_not_a_task_summary` 复现状态串直出的失败，再验证修复。`tty7-core` 定向测试共 32 项通过（历史解析 27 项、协议兼容与序列化 2 项、远程读取与 server 往返 3 项）；其中两项远程客户端测试首次因沙箱禁止绑定本机 socket 失败，授权沙箱外重跑均通过。`cargo test -p tty7 --bin tty7-app --offline -- terminal::agent_title:: terminal::view::gpui_tests::live_agent_title_tracks_identity_and_skips_nested_remote_sessions ui::tab_sidebar::`（62 passed）、`cargo check -p tty7 -p tty7-server --offline`、`cargo fmt --check` 和 `git diff --check` 通过。覆盖完整 ID／宿主／Agent 隔离、同目录多会话读取、超过 500 项的老会话、Codex／Claude 重命名、OpenCode WAL 最新标题、首条消息回退、缓存限频与失败重试、旧异步结果丢弃、手动命名优先和非目标 Agent 行为保留。仅有既有 `download_file` 未使用、测试链接器 unwind 与依赖未来兼容提示；未启动真实桌面或连接真实 SSH 服务器。
- 2026-11-19 11:49 侧边栏样式重构的 Apple Silicon DMG：`cargo build --release --locked --target aarch64-apple-darwin`（8m01s，仅既有 `download_file` 未使用警告）与 `cargo build --release --locked --features updater --bin tty7-updater --target aarch64-apple-darwin`（10.11s）通过；`bash .github/scripts/bundle-macos.sh aarch64-apple-darwin arm64`（hdiutil 沙箱外执行）生成 [dist/tty7-26.10.0-macos-arm64.dmg](/Users/JOYY/workspace/tty7/dist/tty7-26.10.0-macos-arm64.dmg)（38421693 bytes，SHA-256 `52c2ba519c44504df857319e29ad04c81d05c6a4298b93161d7eaf3af5196732`）与 [dist/tty7-26.10.0-macos-arm64.zip](/Users/JOYY/workspace/tty7/dist/tty7-26.10.0-macos-arm64.zip)（33514474 bytes，SHA-256 `8576427147297db06f8fdfd46228f7598ee2ab77caf445a17b362b6aca6b6981`）。DMG CRC VALID、ZIP 完整性、只读挂载含 `tty7.app` 与 `/Applications` 入口、`CFBundleShortVersionString=26.10.0`、三个 thin arm64 可执行文件、ad-hoc `codesign --verify --deep --strict` 和包内／release `dwarfdump` UUID 逐一比对（tty7-app `86F500BC-3BF0-3D3C-AA0A-561AE0A75175`、tty7 `42C63CFE-F0F8-332A-AC20-BC6CE5EA3433`、tty7-updater `E131A12D-F68B-3A55-9EFE-E63F07767A5A`）均通过；已确认新文案 `当前项目` 编入包内主程序、旧 `当前任务` 不再出现；旧 dist 备份至 `.tmp/dmg-build/prev-dist-26.10.0/`；未启动桌面窗口做视觉确认。
- 2026-11-19 参考图侧边栏样式：`cargo test -p tty7 --bin tty7-app 'ui::tab_sidebar::' --offline --no-fail-fast`（56 passed）、`cargo test -p tty7 --bin tty7-app 'ui::i18n::' --offline --no-fail-fast`（8 passed）、`cargo fmt --check` 和 `git diff --check` 通过。已通过界面布局测试检查长分组名、右侧固定图标和双层会话在 180／248／420px 宽度下不重叠或裁切；未完成最新构建的桌面截图比对。
- 2026-11-19 移除左侧边栏搜索框：`cargo test -p tty7 --bin tty7-app 'ui::tab_sidebar::' --offline --no-fail-fast`（55 passed）、`cargo fmt --check` 和 `git diff --check` 通过；未启动桌面窗口进行视觉检查。
- 2026-10-13 14:42 侧边栏品牌副标题与分组名字号改动的 Apple Silicon DMG：`cargo test -p tty7 'ui::tab_sidebar::'`（51 passed）后执行 `cargo build --release --locked --target aarch64-apple-darwin`（14:36:02–14:41:49）与 updater 构建通过，`bash .github/scripts/bundle-macos.sh aarch64-apple-darwin arm64` 生成 [dist/tty7-26.10.0-macos-arm64.dmg](/Users/JOYY/workspace/tty7/dist/tty7-26.10.0-macos-arm64.dmg)（38240496 bytes，SHA-256 `697bbd64757900a0892336b00e672ab23d701b0eb4c34612f27740668f13308d`）与 [dist/tty7-26.10.0-macos-arm64.zip](/Users/JOYY/workspace/tty7/dist/tty7-26.10.0-macos-arm64.zip)（33355311 bytes，SHA-256 `08ae269f2a50fd4b3991f64e563eab6a9430bd3482228dedf2b7453d1048a745`）。DMG CRC VALID、ZIP 完整性、只读挂载含 `tty7.app` 与 `/Applications` 入口、`CFBundleShortVersionString=26.10.0`、三个 thin arm64 可执行文件、ad-hoc `codesign --verify --deep --strict` 和包内／release `dwarfdump` UUID 逐一比对（tty7-app `40F457E3-4F71-3AB0-A4E0-0A69D109A30F`、tty7 `7521001D-B98A-35B5-BE7F-BDCE899FFABA`、tty7-updater `6EEC3F60-57F0-37B1-ADF2-916A4E5580C3`）均通过；已确认新文案 `All in One终端工作台` 编入包内主程序，旧 dist 备份至 `.tmp/dmg-build/prev-dist-26.10.0/`；未启动桌面窗口做视觉确认。
- 2026-10-13 侧边栏品牌副标题文案：`cargo test -p tty7 --bin tty7-app 'ui::i18n::' --offline --no-fail-fast`（8 passed）、`cargo fmt --check` 和 `git diff --check` 通过。
- 2026-10-13 分组名字号增大：`cargo test -p tty7 --bin tty7-app 'ui::tab_sidebar::' --offline --no-fail-fast`（51 passed）、`cargo fmt --check` 和 `git diff --check` 通过；未启动桌面窗口进行视觉检查。
- 2026-10-13 分支图标颜色修复：`cargo test -p tty7 --bin tty7-app 'ui::tab_sidebar::' --offline --no-fail-fast`（51 passed）、`cargo test -p tty7 --bin tty7-app every_git_icon_resolves --offline`（1 passed）、`cargo fmt --check` 和 `git diff --check` 通过；未启动桌面窗口进行视觉检查。
- 2026-10-13 分组名高亮加粗：`cargo test -p tty7 'ui::tab_sidebar::' --offline --no-fail-fast`（51 passed）、`cargo fmt --check` 和 `git diff --check` 通过；未启动桌面窗口进行视觉检查。
- 2026-10-13 参考图侧边栏展示调整：`cargo test -p tty7 'ui::tab_sidebar::' --offline --no-fail-fast`（51 passed）、`cargo check -p tty7 --offline`、`cargo fmt --check` 和 `git diff --check` 通过。新增任务标题回退回归测试，覆盖无标题时工作目录缩写、无目录时占位，以及终端标题和手动命名的保留；未完成最新构建的桌面视觉验证。
- 2026-10-10 侧边栏分组显示调整 Apple Silicon DMG：release 主程序与 updater 构建通过，`bundle-macos.sh` 生成 [dist/tty7-26.9.4-macos-arm64.dmg](/Users/JOYY/workspace/tty7/dist/tty7-26.9.4-macos-arm64.dmg)（约 36M，SHA-256 `43007ecdd7a6184780c6079ac2fe0a3696d1fe1aec22f729f7c702beab7e332f`）与 [dist/tty7-26.9.4-macos-arm64.zip](/Users/JOYY/workspace/tty7/dist/tty7-26.9.4-macos-arm64.zip)（约 32M，SHA-256 `88f635354c9e40a0e107ed071e9093c30902b41d6a923b531ab600f994acb276`）。DMG CRC 校验、只读挂载、`CFBundleShortVersionString=26.9.4`、`/Applications` 入口、三个 thin arm64 可执行文件和 ad-hoc `codesign --verify --deep --strict` 均通过。
- 2026-10-10 分组行仅显示名称与分支：`cargo fmt --check`、`git diff --check` 和 `cargo test -p tty7 'ui::tab_sidebar::' --no-fail-fast` 通过（50 passed）；未启动桌面窗口进行视觉检查。
- 2026-10-10 分组行图标与方括号：`cargo fmt --check`、`git diff --check` 和 `cargo test -p tty7 'ui::tab_sidebar::' --no-fail-fast` 通过（50 passed）；未启动桌面窗口进行视觉检查。
- 2026-09-30 `26.9.4` Apple Silicon DMG／ZIP：release 主程序与 updater 构建通过；`bundle-macos.sh` 生成 [dist/tty7-26.9.4-macos-arm64.dmg](/Users/JOYY/workspace/tty7/dist/tty7-26.9.4-macos-arm64.dmg)（约 36M，SHA-256 `cc22de984e28767ac0b761135752ddb59c9937343ead7cd7a0aa090aa19aeb79`）和 [dist/tty7-26.9.4-macos-arm64.zip](/Users/JOYY/workspace/tty7/dist/tty7-26.9.4-macos-arm64.zip)（约 31M，SHA-256 `ad7720d8f9f0c9a62e64092d841eb19b36914ccf8325f192a2ed2275a1d880d5`）。DMG CRC、只读挂载、版本、`tty7.app`、`/Applications` 入口、三个 thin arm64 可执行文件、ad-hoc `codesign --verify --deep --strict` 和包内／release UUID 比对均通过；ZIP 完整性通过。
- 2026-09-30 合并 `main`（`ef20382`）：`cargo fmt --check`、`git diff --check`、`cargo check -p tty7` 通过；`cargo test -p tty7 'ui::tab_sidebar::' --no-fail-fast`（48 passed）通过；主题预设测试 45 项通过，`dracula_selection_matches_the_signed_off_greys` 仍失败，该断言及其依赖值未被本次合并改动触及，待后续单独校准。
- 2026-09-30 合并冲突收尾：解决 `src/ui/app.rs` 中 `settings_window` 可见性冲突，保留 `main` 所需的 `pub(crate)` 访问及当前分支测试说明；`cargo fmt --check`、`git diff --check`、`cargo test -p tty7 'ui::settings' --no-fail-fast`（53 passed）和 `cargo check -p tty7` 通过，存在项目既有编译警告。
- 2026-09-29 合并 `main`（`4b1336b`）：`cargo fmt --check`、`git diff --cached --check`、`cargo check -p tty7`、`cargo test -p tty7-core --lib agent_hooks --no-fail-fast`（57 passed）和 `cargo test -p tty7 'ui::tab_sidebar::' --no-fail-fast`（48 passed）全部通过。编译仅有项目既有 warning。
- 2026-09-28 合并 `main`（`33d7da6`）：`cargo fmt --check`、`git diff --check`、`cargo check -p tty7` 通过；`cargo test -p tty7-core --lib cli_agent --no-fail-fast`（46 passed）、`cargo test -p tty7-core --lib agent_hooks --no-fail-fast`（55 passed）、`cargo test -p tty7 'ui::tab_sidebar::' --no-fail-fast`（48 passed）全部通过。编译仅有项目既有 warning。
- 2026-09-27 分组 Git Diff 新增行数青色版 26.9.3 Apple Silicon DMG：重新执行 release 主程序构建（3m18s）、updater 构建（5.87s）和 `bash .github/scripts/bundle-macos.sh aarch64-apple-darwin arm64`；生成 [dist/tty7-26.9.3-macos-arm64.dmg](/Users/ttbug/Projects/tty7/dist/tty7-26.9.3-macos-arm64.dmg)（28468204 bytes，SHA-256 `f4c898a613fd4b22aacabd78796326a2ef166d81ab1cb4f47fca782d34465396`）与 updater ZIP（24370419 bytes，SHA-256 `1e38e02435fc9e9d5fcd0db4343e091506714bed02d22f344fa5800313480e6f`）。DMG CRC、只读挂载、`CFBundleShortVersionString=26.9.3`、`tty7.app`、`/Applications` 入口、三个 thin arm64 可执行文件和 `codesign --verify --deep --strict` 均通过；采用 ad-hoc 签名。
- 2026-09-27 分组 Git Diff 新增行数颜色调整：`cargo fmt --check`、`git diff --check`、`cargo test -p tty7 'ui::tab_sidebar::' --no-fail-fast`（50 passed）和 `cargo check -p tty7` 通过。编译仅有项目既有 warning。
- 2026-09-27 分组名青色、Git 分支红色版 26.9.3 Apple Silicon DMG：重新执行 release 主程序构建（3m15s）、updater 构建（5.98s）和 `bash .github/scripts/bundle-macos.sh aarch64-apple-darwin arm64`；生成 [dist/tty7-26.9.3-macos-arm64.dmg](/Users/ttbug/Projects/tty7/dist/tty7-26.9.3-macos-arm64.dmg)（28467976 bytes，SHA-256 `edf98d15b26e14efba80bc38b69daef53b2ab8083a382641e862d44a28ed7d1e`）与 updater ZIP（24369992 bytes，SHA-256 `5272c1868f362e221257f0924eca5cc56da43a987e9c1bd54427068904b9ec51`）。DMG CRC、只读挂载、`CFBundleShortVersionString=26.9.3`、`tty7.app`、`/Applications` 入口、三个 thin arm64 可执行文件和 `codesign --verify --deep --strict` 均通过；采用 ad-hoc 签名。
- 2026-09-27 分组标题颜色调整：`cargo fmt --check`、`git diff --check`、`cargo test -p tty7 'ui::tab_sidebar::' --no-fail-fast`（50 passed）和 `cargo check -p tty7` 通过。编译仅有项目既有 warning。
- 2026-09-27 分组标题字号调整：`cargo fmt --check`、`git diff --check`、`cargo test -p tty7 'ui::tab_sidebar::' --no-fail-fast`（50 passed）和 `cargo check -p tty7` 通过。编译仅有项目既有 warning。
- 2026-09-27 分组到会话 L 型连接线版 26.9.3 Apple Silicon DMG：重新执行 `cargo build --release --locked --target aarch64-apple-darwin`（3m19s）、updater 构建（5.79s）和 `bash .github/scripts/bundle-macos.sh aarch64-apple-darwin arm64`；生成 [dist/tty7-26.9.3-macos-arm64.dmg](/Users/ttbug/Projects/tty7/dist/tty7-26.9.3-macos-arm64.dmg)（28468163 bytes，SHA-256 `f40e957adf4a1415ec829a173876ed2659161e056e7c22b816ea4ea8df4d7cde`）与 updater ZIP（24370372 bytes，SHA-256 `56df33f5cf74e96f281dfb5f40ec6abc9dba27f8b314151c5834a2b56837f0f4`）。DMG CRC、只读挂载、`CFBundleShortVersionString=26.9.3`、`tty7.app`、`/Applications` 入口、三个 thin arm64 可执行文件和 `codesign --verify --deep --strict` 均通过；采用 ad-hoc 签名。
- 2026-09-27 分组到会话连接线：`cargo fmt --check`、`git diff --check`、`cargo test -p tty7 'ui::tab_sidebar::' --no-fail-fast`（50 passed）和 `cargo check -p tty7` 通过。编译仅有项目既有 warning。
- 2026-09-27 26.9.3 Apple Silicon DMG：`cargo build --release --locked --target aarch64-apple-darwin`（5m04s）与 updater 构建（6.47s）通过；`bash .github/scripts/bundle-macos.sh aarch64-apple-darwin arm64` 生成 [dist/tty7-26.9.3-macos-arm64.dmg](/Users/ttbug/Projects/tty7/dist/tty7-26.9.3-macos-arm64.dmg)（28467755 bytes，SHA-256 `73557ca99f26f564e050f711d9b6625bc9a85ea825a5df517b712690e9296a8d`）与 updater ZIP（24368365 bytes，SHA-256 `01da8263980cf814f88843cc4c53aadf7618972d631d788fad4549440b71c757`）。DMG CRC VALID，只读挂载含 `tty7.app` 与 `/Applications` 入口，`CFBundleShortVersionString=26.9.3`，包内三个可执行文件均为 thin arm64，`codesign --verify --deep --strict` 通过；采用 ad-hoc 签名，旧 dist 已备份至 `/private/tmp/tty7-dist-backup-dmg-20260927`。
- 2026-09-27 合并 `main`（`d0e42fa`）：`cargo fmt --check`、`git diff --check`、`cargo check -p tty7` 通过；`cargo test -p tty7-core --lib cli_agent` 45 项、`cargo test -p tty7-core --lib agent_hooks` 54 项、`cargo test -p tty7 'ui::settings::' --no-fail-fast` 53 项、`cargo test -p tty7 'ui::tab_sidebar::' --no-fail-fast` 50 项、`cargo test -p tty7 'ui::right_panel::' --no-fail-fast` 6 项全部通过。编译仅有项目既有 warning。
- 2026-09-24 10:01 DMG 重新交付（合并 `main` 二次合并后）：修复 `facc22c` 合并冲突丢失的 `src/ui/right_panel.rs` 中 `TAB_ROW_HEIGHT` 常量定义（main 侧 9032786 引入，使用处保留但常量被删，导致 release 构建失败），补回常量并跑 `cargo test -p tty7 ui::right_panel --no-fail-fast`（5 passed）与 `cargo fmt --check`。`cargo build --release --locked --target aarch64-apple-darwin`（4m03s，既有警告）与 updater 构建通过；`bash .github/scripts/bundle-macos.sh aarch64-apple-darwin arm64`（hdiutil 沙箱外执行）生成 `dist/tty7-26.9.3-macos-arm64.dmg`（28217184 bytes，SHA-256 `e90ccd05c2d94c609b819f17f19e6e5c30f9fcfd778cb2082b680272f7009948`）与 `dist/tty7-26.9.3-macos-arm64.zip`（24117125 bytes，SHA-256 `36199a98559a1dabce59359a6f192882f56f5ed3cf3f647e418326e1a9b46888`）。DMG CRC 全段验证通过，只读挂载含 `tty7.app` 与 `/Applications` 入口，`CFBundleShortVersionString=26.9.3`，包内 `tty7-app`（`E2DF137A-E1AB-3A88-8C2B-3C4D267FEA34`）、`tty7`（`6E3474E9-D444-3F6F-991F-E1A9E5A74900`）、`tty7-updater`（`EB75E05E-58C7-3A15-AD6C-C5B89B4D64AC`）均为 thin arm64 且 UUID 与本次 release 产物逐一比对一致，`codesign --verify` 通过。打包前旧 dist 已备份至 `/private/tmp/tty7-dist-backup-rebuild-20260924`。
- 2026-09-24 09:10 合并 main 后的 DMG 重新交付：`cargo build --release --locked --target aarch64-apple-darwin`（5m04s）与 updater 构建通过；`bash .github/scripts/bundle-macos.sh aarch64-apple-darwin arm64` 生成 `dist/tty7-26.9.3-macos-arm64.dmg`（28217178 bytes，SHA-256 `4aa945bc2e277720ac980b1d42dceb98e16b6377c9a0c1c9af31dd0564dcced6`）与 `dist/tty7-26.9.3-macos-arm64.zip`（24117153 bytes，SHA-256 `3a63db436815cbafa146c1697088507651da10439175d657c26bdc19be118d3f`）。DMG CRC VALID，只读挂载含 `tty7.app` 与 `/Applications` 入口，`CFBundleShortVersionString=26.9.3`，包内 `tty7-app`（`9EA82965-F761-388E-A1A0-32DD3C1DFCEE`）、`tty7`（`6E3474E9-D444-3F6F-991F-E1A9E5A74900`）、`tty7-updater`（`EB75E05E-58C7-3A15-AD6C-C5B89B4D64AC`）均为 thin arm64 且 UUID 与 release 产物逐一比对一致，app 签名验证通过。打包前旧 ZIP 已备份至 `/private/tmp/tty7-dist-backup-repack-20260924`。打包前验证：`cargo fmt --check`、`git diff --check`、cli_agent 38、agent_hooks 52、ui::settings 62、terminal::remote 94 项测试全部通过。
- 2026-09-24 合并 `main` 冲突处理：`cargo fmt --check`、`git diff --check`、`cargo check -p tty7` 通过；`cargo test -p tty7-core --lib cli_agent` 38 项、`cargo test -p tty7-core --lib agent_hooks` 52 项、`cargo test -p tty7 'ui::settings::' --no-fail-fast` 62 项、`cargo test -p tty7 'terminal::remote::' --no-fail-fast` 94 项全部通过。编译仅有项目既有 warning。
- 2026-09-23 server 下载源切换：`cargo test -p tty7-core --lib daemon::install:: --offline` 在沙箱外 142 项通过（沙箱内 8 项受本地端口绑定与 `ps` 权限限制）；`cargo fmt --check`、`git diff --check` 通过。未重新打包客户端。
- 2026-09-23 14:04 下载源切换后的 DMG 重新交付：`cargo build --release --locked --target aarch64-apple-darwin`（6m58s）与 updater 构建通过；`bash .github/scripts/bundle-macos.sh aarch64-apple-darwin arm64` 生成 `dist/tty7-26.9.2-macos-arm64.dmg`（27 MiB，SHA-256 `a8cc61d504644ae5e6b08026aa34a27deebbff802e885cf21a4db0e23cbc4608`）和 `dist/tty7-26.9.2-macos-arm64.zip`（23 MiB，SHA-256 `1f42c9afe5316b6e53b85c2bab83793d4229ca6893c23fb9f38c2f955de84ee7`）。DMG CRC VALID，只读挂载含 `tty7.app` 与 `/Applications` 入口，`CFBundleShortVersionString=26.9.2`，包内 `tty7-app`、`tty7`、`tty7-updater` 均为 thin arm64，UUID 分别为 `B1A3834C-9416-3C4E-A714-BBD11C34E59B`、`620925C8-A034-3D82-B092-8051238BBB1A`、`5AC20CD3-6444-3EA0-8136-4C2D7C9962F3`，与 release 产物一致；app 签名验证通过，二进制包含 `https://github.com/ttbug/tty7/releases/download`。旧 dist 已备份至 `/private/tmp/tty7-dist-backup-repack-20260923`。
- 2026-09-23 12:53 DMG 重新交付（xview 1.9）：代码在上次 11:57 出包后仍有 12:37–12:42 的改动，故重新构建。`cargo build --release --locked --target aarch64-apple-darwin`（6m32s，25 条既有警告）与 `cargo build --release --locked --features updater --bin tty7-updater --target aarch64-apple-darwin` 通过；`bash .github/scripts/bundle-macos.sh aarch64-apple-darwin arm64` 生成 `dist/xview-1.9-macos-arm64.dmg`（28164367 bytes，脚本内原名 `tty7-26.9.2-macos-arm64.dmg`，按上次 `xview-1.8` 递增重命名）与 `dist/tty7-26.9.2-macos-arm64.zip`（24012652 bytes）。包内三个主程序 UUID 与 release 产物逐一比对一致（tty7-app `18286FCE-436C-3943-B219-FD85A37F11A7`、tty7 `620925C8-A034-3D82-B092-8051238BBB1A`、tty7-updater `5AC20CD3-6444-3EA0-8136-4C2D7C9962F3`），排除旧版混入。DMG CRC VALID，只读挂载含 `tty7.app` 与 `/Applications` 入口，`CFBundleShortVersionString=26.9.2`，ad-hoc 签名 arm64。DMG SHA-256 `d6ee301f5fea03008e25b423e4fdfa5f02d020dea3b1479178e4c45e40a063d8`，ZIP SHA-256 `e9c36856b2f1349d6fcb8b08eab5529069e46563532f7c35214be8a2cd631144`。旧 dist 产物已备份至 `/private/tmp/tty7-dist-backup-20260923`（打包脚本会清空 dist）。

- 2026-09-23 11:57 DMG 重新交付：`cargo build --release --locked --target aarch64-apple-darwin`（6m48s，含 25 条既有警告）与 updater 构建通过；`bash .github/scripts/bundle-macos.sh aarch64-apple-darwin arm64` 生成 `dist/tty7-26.9.2-macos-arm64.dmg`（28087681 bytes）与 updater ZIP（24000458 bytes）。`hdiutil create` 在沙箱内报「设备未配置」，在沙箱外重跑通过；根因是设备节点与磁盘映像服务不可达，与旧挂载无关（`mount` 无残留 tty7 卷）。DMG CRC 校验 VALID，只读挂载后含 `tty7.app` 与 `/Applications` 入口，ad-hoc 签名、版本 `26.9.2`、三个 thin arm64 Mach-O 与新 UUID（tty7-app `3F8738C6-9822-3B92-9CA3-5F3CDD48C952`、tty7 `73A934F6-C1B6-3532-A8DE-898ED108F74C`、tty7-updater `06AA1C9A-5411-3350-95CC-08DF478FC466`）均通过。DMG SHA-256 `ad998cccb37de418a5bb150d4e08e1e59cdfca58c5728079ad86e52e829fccbb`，ZIP SHA-256 `1bee825b6c5ff4515ab73eeb0e9e92768f2abfe349f7fe836d56c9ca2abcf818`。旧 dist 产物已备份至 `/private/tmp/tty7-dist-backup-115616`（打包脚本会清空 dist）。
- 首次远程认证弹窗修复：`cargo fmt --check`、`cargo test -p tty7 'ui::remote_workspace::' --no-fail-fast`（38 passed）、`cargo test -p tty7 'ui::remote_connect::' --no-fail-fast`（25 passed）、`git diff --check` 通过。
- 认证弹窗层级修复：`cargo test -p tty7 ui::ssh_prompt:: --no-fail-fast`（16 passed）、`cargo test -p tty7 ui::remote_ --no-fail-fast`（63 passed）；`cargo build --release --locked --target aarch64-apple-darwin` 和 updater 构建通过。`dist/tty7-26.9.2-macos-arm64-authfix.dmg` 通过 CRC、应用签名、版本和 arm64 UUID 校验，SHA-256 为 `abdd339ad71a8c55d63a5b619fcebfc1c0fbe7cfbc5bb1d43096275aaf406731`；最新 updater ZIP SHA-256 为 `8eee2f1a250e561fbce1d90b1fed507deca3cf86a2ba03a5628372e104a3c10e`。
- 2026-09-22 11:58 旧交付包：DMG SHA-256 `078f1d2b554f02693e71f69de0b2f077afcdc609742aace832d5db6591e4d8de`，ZIP SHA-256 `409ffc32132d73512fe676fffc5a889d59d7ac82aa93a8f64b4941620e9471b1`。CRC 和 staging bundle 签名／架构检查通过，但未等待 GUI release 构建结束，包内主程序仍为旧版，不能作为认证修复交付。此前 `hdiutil create` 的设备错误未完成权限排查，不能确定由旧挂载导致。

- RSA SSH 认证修复：`cargo fmt --check`、`git diff --check` 通过；`cargo test -p tty7-core --lib daemon::ssh::auth` 因无法更新既有 `russh`／`zed` Git 依赖而未启动测试，待网络或本地 Cargo 缓存恢复后补跑。
- RSA SSH 修复 DMG：`cargo build --release --locked --target aarch64-apple-darwin`、updater 构建和 `.github/scripts/bundle-macos.sh` 通过；DMG CRC、ad-hoc 签名、版本 `26.9.2`、三个 thin arm64 Mach-O 均通过校验。DMG SHA-256：`26d095ae5519ce0aedd50e0ddb8f64dfd203b36b75cbd29e3d50c919151ef0c8`；updater zip SHA-256：`12cfb79d009bf9be150575c05e61243124a6b13c2f6264799687f750bb1411bd`。

- `cargo fmt --check`、`cargo test -p tty7-core --lib cli_agent`（36 passed）、`cargo check -p tty7`、`git diff --check` 通过；现有运行中的旧 tty7 daemon 尚未重启，需重启后验证已存在的 MiniMax Code 会话行。

- MiniMax Hook 补充修复：`cargo test -p tty7-core --lib agent_hooks` 47 项通过，覆盖远程宿主名称、带空格进程路径、首个标记每个字节截断点、本地 staging 局部写入失败及外部图标保护；`cargo fmt --check`、`cargo check -p tty7` 和 `git diff --check` 通过，编译仍有既有警告。

- `cargo fmt --check`：通过。
- `cargo check -p tty7`：Command Code 集成后通过，存在既有编译警告。
- `cargo test -p tty7-core --lib cli_agent`：34 个测试通过（含新增 Command Code 检测/resume/免持久化测试）。
- `cargo test -p tty7-core --lib agent_hooks`：35 个测试通过（含 Command Code hook 路径、安装回读写与 PreToolUse 回合开始映射测试）。
- `cargo test -p tty7 'ui::tray::icon::'`：5 个测试通过（含逐 agent 校验 glyph 颜色）；复查修正 icon_rgb 后回归通过。
- `cargo test -p tty7-core --lib core::tab_view`：8 个测试通过。
- `cargo test -p tty7 'ui::tab_sidebar::'`：31 个测试通过。
- `cargo check -p tty7`：侧边栏标题修复后通过，存在既有编译警告。
- `git diff --check`：通过。
- `cargo test -p tty7 'ui::tab_sidebar::'`：31 个测试通过。
- `cargo check -p tty7`：通过，存在既有编译警告。
- `cargo fmt --check`：Command Code 识别与纯文本回合修复后通过。
- `cargo test -p tty7-core --lib cli_agent`：35 个测试通过（新增 `cmd`/`cmd.exe` 排除、`commandcode` 检测及连续纯文本 Stop 计数回归）。
- `cargo test -p tty7-core --lib agent_hooks`：35 个测试通过。
- `cargo test -p tty7 'terminal::view::gpui_tests::a_'`：57 个测试通过（含连续 Done 回合、重建、重连及未读标记回归）。
- `cargo check -p tty7`：Command Code 三项修复后通过，存在既有编译警告。
- `cargo build`：使用 `rustc 1.98.1` 通过，存在既有编译警告。
- `cargo build --release --locked --target aarch64-apple-darwin`：通过，存在既有编译警告。
- macOS DMG：CRC 校验、只读挂载、`tty7.app` 与 `/Applications` 入口检查、ad-hoc 签名和三个可执行文件的 thin arm64 架构检查均通过；SHA-256 为 `c36edaf2c265a0a2622e648173e8ebe75f59769bd0562c6870af545d7ffe98c3`（2026-09-18 22:19 重新构建，包含品牌区 xview、分组标题 13px 与青色标题最新改动，27946031 bytes，同时生成 updater zip）。
- macOS DMG：CRC 校验、只读挂载、`tty7.app` 与 `/Applications` 入口检查、ad-hoc 签名和三个可执行文件的 thin arm64 架构检查均通过；SHA-256 为 `1e1bb457652260c156d9147a0e3cb0926748326b42ef5248dcfe36a7c4c01fc0`（2026-09-18 23:25 重新构建，包含 Command Code agent 集成与图标对比度修正，27947091 bytes，同时生成 updater zip，其 SHA-256 为 `dc971b9821c11003650512b3f965a7f4375007674eef89449ae91784f62c88f5`）。
- macOS DMG：侧边栏 Agent/会话行修复后重新构建并通过 CRC、只读挂载、`tty7.app` 与 `/Applications` 入口、ad-hoc 签名和三个可执行文件 thin arm64 架构检查；SHA-256 为 `cbb8143fb8f280fc7fcc4967dcfd063001fd2b3cb358615b010bb4b6ac94dffe`（2026-09-18 23:53，27947091 bytes）；updater zip SHA-256 为 `089d5e91af272a87e32e00554458d7605eb20a8343c282f32ef6d4491879fe56`。
- macOS DMG：Command Code PreToolUse 状态修复后重新构建并通过 CRC、只读挂载、`tty7.app` 与 `/Applications` 入口、ad-hoc 签名和三个可执行文件 thin arm64 架构检查；SHA-256 为 `f1c18607d55cebe0d9279b3004ff22fa9131e6d43ec7d750d20dc7efd47f7f21`（2026-09-19，27946891 bytes）；updater zip SHA-256 为 `483698b5df8a76bbe6a316fb35b971b643f9b30ef6ed2b5f44cf1b66f6d2da48`。
- macOS DMG：Command Code 专属图标落地后重新构建（`cargo build --release --locked --target aarch64-apple-darwin` + `--features updater --bin tty7-updater` + `bundle-macos.sh`）并通过 CRC 校验、只读挂载、`tty7.app` 与 `/Applications` 入口、ad-hoc 签名、三个可执行文件 thin arm64 架构检查，另确认 `icons/agents/command-code.svg` 已编入包内二进制；SHA-256 为 `ead260a9cad50a98a02a1cc411f22b6921fa706352798fae883e9535f071bbdf`（2026-09-19 09:19，27946665 bytes）；updater zip SHA-256 为 `38036955f2efc5e4e4ce213a002531b6e957b7c483006277a7af40d9c704b2ef`（23858675 bytes）。挂载点已卸载、临时目录已清理。
- macOS DMG：包含 Command Code 进程识别、`commandcode` alias 及纯文本回合状态修复的 Apple Silicon 版本已重新构建；release 与 updater 构建、DMG CRC、只读挂载、`tty7.app` 与 `/Applications` 入口、ad-hoc 签名、三个可执行文件 thin arm64 架构及 Command Code 图标资源检查均通过。DMG 为 `dist/tty7-26.9.2-macos-arm64.dmg`，SHA-256 为 `ec60d70242878617211ef58a0f76d026902d08c14c1f745d5a6e87a88109c23c`（2026-09-19 23:33，27946999 bytes）；updater zip SHA-256 为 `1dc30d7e30f82112668d0ff9707221b2c9bff2b0354aaf0b5f6ea0f33f7ee0ea`（23859453 bytes）。采用 ad-hoc 签名，适合本机测试，分发到其他 Mac 可能触发 Gatekeeper。
- `cargo fmt --check`：通过。
- `cargo test -p tty7-core --lib cli_agent`：34 个测试通过（含 Command Code 专属图标后的 fallback 断言）。
- `cargo test -p tty7 every_agent_icon_resolves`：通过（含 command-code.svg 注册校验）。
- `cargo check -p tty7`：通过，存在既有编译警告。
- `cargo fmt --check`：MiniMax Code 第一阶段实现后通过。
- `git diff --check`：MiniMax Code 第一阶段实现后通过。
- `cargo test -p tty7-core --lib cli_agent`：36 个测试通过（含 MiniMax Code 入口识别、Resume、Windows 路径和无 Fork 回归）。
- `cargo test -p tty7-core --lib agent_hooks`：35 个测试通过（MiniMax Code 明确回退为无 tty7 Hook Agent）。
- `cargo test -p tty7 every_agent_icon_resolves`：通过（含 minimax-code.svg 注册校验）。
- `cargo check -p tty7`：MiniMax Code 第一阶段实现后通过，存在既有编译警告。
- `cargo test -p tty7-core --lib agent_hooks`：38 个测试通过（含 MiniMax Code Plugin 数据目录、原生包安装／卸载、事件结构和外部内容保护）。
- `cargo test -p tty7-core --lib cli_agent`：36 个测试通过。
- `cargo test -p tty7 'ui::settings::'`：50 个测试通过（含新增 Command Code、MiniMax Code 搜索索引）。
- `cargo test -p tty7 'ui::i18n::'`：7 个测试通过（英文、中文、日文翻译覆盖）。
- `cargo test -p tty7 every_agent_icon_resolves`：通过。
- `cargo check -p tty7`：通过，存在项目既有编译警告。
- `cargo test -p tty7-core --lib agent_hooks`：41 个测试通过（含 MiniMax 环境变量白名单、Node 入口 Resume、部分包恢复和中间目录符号链接保护回归）。
- `cargo test -p tty7-core --lib cli_agent`：36 个测试通过。
- `cargo test -p tty7 'ui::settings::'`：50 个测试通过。
- `cargo test -p tty7 'ui::i18n::'`：7 个测试通过。
- `cargo test -p tty7 every_agent_icon_resolves`：通过。
- `cargo fmt --check`、`git diff --check`：通过。
- `cargo check -p tty7`：通过，存在项目既有编译警告。
- `cargo test -p tty7-core --lib agent_hooks`：44 个测试通过，新增 MiniMax 截断文件恢复、悬空符号链接保护和 tty7 宿主进程归属回归。
- `cargo test -p tty7-core --lib cli_agent`：36 个测试通过。
- `cargo test -p tty7 'ui::settings::'`：50 个测试通过。
- `cargo test -p tty7 'ui::i18n::'`：7 个测试通过。
- `cargo test -p tty7 every_agent_icon_resolves`：1 个测试通过。
- `cargo test -p tty7-core --lib host::local::tests`：52 个测试通过；4 个文件监视器时序测试在本次环境未收到事件，属于非本次改动覆盖的既有 watcher 测试失败。
- `cargo fmt --check`、`git diff --check`：通过。
- `cargo check -p tty7`：通过，存在项目既有编译警告。
- `cargo build --release --target aarch64-apple-darwin` + `--features updater --bin tty7-updater`：MiniMax Code 集成后通过，存在项目既有编译警告。
- macOS DMG：MiniMax Code 集成后重新构建（`bundle-macos.sh aarch64-apple-darwin arm64`）并通过 CRC 校验、只读挂载、`tty7.app` 与 `/Applications` 入口、ad-hoc 签名、三个可执行文件 thin arm64 架构检查与 `CFBundleShortVersionString=26.9.2`。DMG 为 `dist/tty7-26.9.2-macos-arm64.dmg`，SHA-256 为 `bd3724b6c16ecc04e665be090dc6dc1b40f97da536ba2b0dcad72e3026fc036b`（2026-09-20 22:55，27983363 bytes）；updater zip SHA-256 为 `c6e2ce03e4a92de58921222270034ba32f7927e12f53a11051c1e846942b2c85`（23899733 bytes）。采用 ad-hoc 签名，适合本机测试，分发到其他 Mac 可能触发 Gatekeeper。挂载点已卸载、临时目录已清理。
