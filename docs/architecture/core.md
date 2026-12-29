# 采集层 argus-core

`crates/argus-core` 分为无条件编译的领域核心与 `#[cfg(windows)]` 系统采集及控制两层，领域模型通过 `aarch64-apple-darwin` 目标检查。采样结果以 `Snapshot` 提供给应用层、界面与诊断示例，本页说明模块职责、诊断文案与示例程序。

## 模块

`inspector.rs` 定义按进程实例查询的句柄、文件、模块与线程模型，`inspector/native.rs` 在 Windows 上按需读取。宿主命令 `inspect_process` 经 `argus-service::inspector` 启动当前权限的辅助进程，复用句柄扫描的 Job 和有界管道读取；不经过特权服务 IPC。对象名称查询、句柄关闭与模块枚举均在辅助进程内执行，超时后回收辅助进程并保留部分结果。查询结果不写入周期快照或历史记录。

`inspector/native/files.rs` 为文件页签提供专用扫描：通过本进程的 NUL 探针取得 File 类型索引，先筛选目标表中的 File 条目，再在复制句柄上核对类型与磁盘类别。管道和字符设备不查询名称，路径转换复用 `PathResolver`。结果以文件条目返回，复用原查询的时限、续扫、目标实例核验和部分结果状态。

下表按子模块分组列出采集层的职责，机制与边界见各行链接的章节。

| 子模块 | 职责 | 详见 |
| --- | --- | --- |
| `collector.rs`、`identity.rs`、`units.rs`、`monitors.rs` | `CollectorWith` 采集源特征、进程身份值对象、单位换算与监控领域模型 | [进程快照](core/process.md#进程快照) |
| `process.rs`、`process/`、`cycles.rs`、`cpu.rs`、`system.rs` | 完整快照、轻量名单、异步查询与缓存句柄、CPU 周期占用、内存与可选列读取 | [进程与系统采集](core/process.md) |
| `paths.rs`、`meta.rs`、`package.rs`、`webview.rs`、`work_units.rs`、`app_windows.rs`、`details.rs` | 映像路径、文件描述与图标、MSIX 应用包、WebView2、浏览器子进程任务与角色、任务栏窗口及单进程详情 | [进程与系统采集](core/process.md) |
| `gpu_process.rs`、`disk_process.rs`、`net_process.rs`、`power.rs`、`leaks.rs` | 每进程 GPU、磁盘、ETW 网络收发（含快速刷新）、电源估算与泄漏检测 | [进程与系统采集](core/process.md) |
| `actions.rs`、`error.rs`、`dump.rs`、`debugger.rs`、`rules.rs` | `InstancePolicy` 核验的进程控制、结构化错误、内存转储、即时调试器与规则引擎 | [进程操作与会话](core/operations.md) |
| `services.rs`、`startup.rs`、`sessions.rs`、`connections.rs`、`filelock.rs`、`handles.rs` | 服务、启动项与计划任务、登录会话、网络连接、Restart Manager 与 File 句柄枚举 | [进程操作与会话](core/operations.md) |
| `history/`、`history/watch/`、`watch.rs` | 按日五秒帧与分钟合并历史记录、空闲索引回收与 `WatchRecorder` 进程观察 | [历史记录与进程观察](core/history.md) |
| `hardware/` | CPU、传感器、内存、磁盘（含按需详情）、网络、显卡与 NPU 设备采集 | [硬件采集](core/hardware.md) |
| `diagnostics.rs`、`diagnostics/`、`i18n.rs`、`os_message.rs` | 诊断日志、启动跟踪与集合内存估算、内嵌原生文案及 Windows 系统消息查询 | [诊断与文案](#诊断与文案) |
| `pdh.rs`、`nt.rs`、`bounded_worker.rs`、`privilege.rs`、`theme.rs`、`serde_intern.rs`、`util.rs` | PDH/NT 原生封装、有界后台工作线程、提权检查、系统主题与版本识别、夹具驻留与共用工具 | 无 |

## 外设状态与电量

`devices::Monitor` 按需启动后台线程，单独维护外设列表。读取方通过 `Devices::snapshot` 共享最近一次结果。外设查询不占用进程采样线程，也不写入历史记录。

Windows 通过配置管理器枚举 USB 设备，按物理父节点合并复合设备的多个接口。经典蓝牙设备按地址关联设备容器，只展示已连接设备的电量。系统保留的断开前读数不参与显示。

设备页与托盘共用一个采集线程，监听 HID 和音频接口变化，合并短时间内的通知。设备页或托盘电量卡片可见时，每 60 秒重新核对列表，每隔约 2 秒查询本机蓝牙连接状态，不主动搜索附近设备。状态变化时重新关联电量。仅托盘电量或低电量提醒在后台启用时，每 120 秒核对一次，重新打开设备页或悬停卡片时立即复查。两项功能都停用且设备页不可见时停止采集。

对于已验证的 `373B:10C9` 接收器，采集器保留厂商接口标识，每次查询前核对报告描述符。设备页或托盘电量卡片可见时，收到回复后等待 220 毫秒再查询。正常响应时，三次查询各限 205 毫秒，失败后间隔 10 毫秒复查。鼠标静置时回复间隔可达约 1 秒，此时改用一次最长 850 毫秒的等待，减少重复请求。确认断开后清除读数，每次查询最多等 350 毫秒，再间隔 100 毫秒重试。收到有效回复即恢复在线。手动刷新会跳过缓存。无法仅凭超时区分休眠、切换模式和关机。

设备快照变化后，采集线程通知界面更新，读数不变时不因测量时间变化重绘。指针停在托盘图标上时，采集利用卡片出现前的 400 毫秒提前开始。启用外设电量后，卡片在首次核对期间为电量留空，等到有读数时填入。悬停开始约 1.3 秒后仍没有读数，则恢复操作提示。

## 诊断与文案

`diagnostics.rs` 记录原始错误码、固定的错误类别及直接参与失败的路径。路径限长并转义，重复失败按原因限频。服务和提权助手通过有界缓冲区向宿主传递诊断。

`diagnostics/startup.rs` 提供启动跟踪：宿主以 `--startup-trace` 启动（见[启动参数](../development/gpui/verification.md#启动参数)）或运行[启动诊断](../development/README.md#启动诊断)工具时，日志目标 `argus_startup` 才启用。每个阶段或设备查询只记录首次调用的开始、结束与耗时，原生调用另记返回码。阶段名与查询编号固定，不记录调用方的数据。

`diagnostics/memory.rs` 仅汇总缓存与容器的条目数和估算字节数，不读取键或有效载荷内容。

`i18n.rs` 在编译时嵌入 `locales/*/native.json`，向外提供 `tr!` 宏按当前语言查找文案。进程级语言默认取父进程通过 `ARGUS_LOCALE` 传入的值，否则为 Windows 显示语言，宿主再按设置覆盖。

`os_message.rs` 按错误码查询 Windows 系统消息，优先使用界面语言，查询顺序见[系统消息](../development/i18n.md#系统消息)。

`argus-core` 自身的操作与扫描模块不直接调用 `tr!`，而是返回结构化的 `ActionError`、`HandleScanIssue` 与 `HandleFailure` 枚举。这些枚举仅提供诊断描述方法，在宿主与界面的边界统一译为本地化提示。

## hardware/

`hardware/` 读取性能页的设备数据，各模块的职责与 CPU、传感器、磁盘、显卡和 NPU 的采集方式见[硬件采集](core/hardware.md)。温度查询与 NVMe 协议查询只发给几种 Windows 自带存储驱动之上的磁盘，原因见[存储驱动的限定](core/hardware.md#存储驱动的限定)。

## 磁盘详情接口

磁盘详情是按物理磁盘编号的单次只读查询，各文件的职责、调用流程、返回项与单位见[磁盘详情接口](core/disk-details.md)。ATA/SATA 磁盘的已适配型号、计数单位与映射依据见其中的 [ATA 健康数据](core/disk-details.md#ata-健康数据)。

## 示例

运行 `cargo run -p argus-core --example devices` 查看外设类型、连接状态、电量和充电标志。参数 `--names` 显示设备名称，仅供本地核对。`--bench` 测量首次采集、缓存读取和重复枚举的耗时。`--monitor` 运行约 131 秒，输出读数的时间间隔与进程专用内存增量。

`crates/argus-core/examples/` 与 `crates/argus-service/examples/` 下的示例程序用于核对采集行为与耗时。运行命令与参数见开发指南的[验证采集数据](../development/README.md#验证采集数据)，特权服务相关的示例见[示例程序](privileged-service.md#示例程序)。
