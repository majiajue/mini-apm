# mini-apm 进度文档

> 最近更新于 2026-12-11
>
> 设计版本 [design.md](design.md) v0.6
>
> 本轮在 macOS 验证，此前在 Windows 验证。
> 当前优先迭代：M9 DuckDB 存储与链路、指标页面

## 1. 当前结论

- M0–M4、M7、M8 已完成并通过本地真实请求验证。
- **M9-1、M9-2 已完成并通过离线构建、真实 HTTP、真实探针和重启恢复验证**。当前代码默认使用 DuckDB `data/mini-apm.duckdb`，四类数据幂等写入、重启可查，不默认双写 JSONL。
- Quack 可选后端已实现并完成本机双进程 PoC。见 [4.9](#49-quack-可选后端-poc2026-12-10)。
- Rust Collector 已完成独立端口 PoC，支持内嵌 DuckDB 和 Quack，沿用探针协议和控制台。见 [4.10](#410-rust-collector-poc2026-12-10)。
- 12 月 10 日本机源码核对发现已有 JSONL 导入器、链路/指标查询、七个控制台页面和告警规则。告警事件生命周期本机验收见 4.7。M9-3/M9-4 仍需补齐逐项验收，M9-5 容量基线待测。
- M5、M6 保持待做；M6 安装 WSL 编译工具和 JRE 前仍需单独确认。

## 2. 里程碑状态

| 里程碑 | 状态 | 已有证据 / 下一步 |
|---|---|---|
| M0 工程骨架 | 已完成 | 离线 Maven 构建与探针组装通过，收集端和四个演示服务可启动 |
| M1 注入与隔离 | 已完成 | `/agent/check` 返回 bridge 可见、ASM 和 agent-core 不可见 |
| M2 数据通路 | 已完成 | Java、Node.js、Python 进程注册和指标可查询，批量 gzip 上报已跑通 |
| M3 HTTP 入口 | 已完成 | 正常、慢请求、异常请求均有链路；错误状态和慢耗时已验证 |
| M4 JDBC、HTTP 出口、跨进程 | 已完成 | 两条跨语言链均为正确的 8 个 span；JDBC、HTTP 出口和跨服务父子关系已验证 |
| M5 采样、容错、开销 | 待实施 | 已有基础采样/队列代码，但未完成采样比例、队列上限和 P99 开销验收 |
| M6 Linux 自动注入 | 待实施 | 需要在 WSL 安装编译工具和 JRE，安装前需用户确认 |
| M7 Node.js 探针 | 已完成 | Node → Java → Java 同一 traceId，ENTRY/EXIT/JDBC 关系正确 |
| M8 Python 探针 | 已完成 | Python → Java → Java 同一 traceId，ENTRY/EXIT/JDBC 关系正确 |
| M9 DuckDB 存储与链路、指标页面 | 实施中 | M9-1/M9-2 已完成并验证；M9-3/M9-4 已有实现、部分验证，M9-5 全量验收待做 |

## 3. 已验证的当前基线

2026-12-09 Windows 全链基线（本轮本机验证见 4.7）：

- `bash scripts/build.sh`：通过，离线构建和 `dist/agent` 组装成功。
- 织入器自测：输出 `SELFTEST PASS`，覆盖引用、整数、布尔、long、float、double、void 和异常路径。
- Node.js / Python 语法检查：通过。
- 端到端检查：输出 `ALL E2E CHECKS PASS`。
- M1 隔离、M2 进程与指标、M3 异常与慢请求、控制台 HTTP 200：通过。
- Node 链和 Python 链：各 8 个 span，无多余重入 span；下游父节点为对应 EXIT span；跨语言时间顺序正确。
- 控制台地址：`http://127.0.0.1:7070/`。

本轮修复并验证的链路问题：

1. Java、Node.js、Python 统一使用“单调钟 + 启动偏移”的 epoch 微秒时间戳。
2. 同一 `HttpURLConnection` 内重入 `getInputStream()` 不再产生多余 span。
3. `traceparent` 使用本次 EXIT 的 spanId，跨服务父子关系不再直接挂到调用方 ENTRY。
4. 埋点处理期间抑制重入，避免读取 HTTP 状态码形成递归。

## 4. M9 当前迭代进度

### 4.1 已交付

- [x] 核对当前 Store、查询 API 和链路页面实现。
- [x] 确定 DuckDB 为收集端内嵌目标数据库，四类数据都纳入迁移。
- [x] 设计 traces、spans、metrics、events、processes 等表及幂等键。
- [x] 设计单写批量事务、查询连接、启动/停止和失败响应语义。
- [x] 设计 JSONL 只读迁移、断点续传、去重与计数校验。
- [x] 设计链路筛选、游标分页和跨服务详情 API。
- [x] 设计链路页签、树形瀑布图、span 侧栏、URL 状态和浏览器验收。
- [x] 设计按 traceId 聚合的跨服务列表、稳定展示根和参与实例筛选。
- [x] 设计 JVM/Node.js/Python 指标映射、真实时间轴、GC 差分、缺测/重置和图表状态。
- [x] 设计进程数据状态及链路、指标按实例和时间窗双向联动。
- [x] 补充现代化视觉方向、桌面线框、设计令牌、组件样式、响应式和可访问性规范。
- [x] 将 M9 v0.4 目标写入 [design.md](design.md) 第 11 节。
- [x] v0.5 按用户参考界面明确顶部链路摘要、左侧 Call Tree、Call Map 和右侧节点详情/瀑布工作区及联动验收。
- [x] 新增 `TelemetryStore`、`TelemetryType` 和链路/指标/进程 DTO，抽取 `MemoryJsonlStore`，并将旧 `Store` 改为 JSON 适配层。
- [x] 存储边界代码通过离线构建、探针自测和独立端口真实 HTTP 回归；旧响应外壳、重复写入、重启不恢复和 JSONL 行为保持不变。
- [x] 准备并验证 DuckDB JDBC `2.0.1.0` 离线依赖，固定 POM 版本和显式组装脚本。
- [x] 实现 `DuckDbStore`：schema、单写队列、批量事务、幂等/冲突检查、独立查询连接、文件锁和停止生命周期。
- [x] 默认收集端切换到 `data/mini-apm.duckdb`，四类数据重启可查，不默认双写 JSONL；新增 `/api/events` 查询。
- [x] 通过重复/冲突/并发 HTTP、第二进程锁、重启恢复和真实 Node.js/Python → Java 探针验证，详见 4.5。

### 4.2 阶段状态

| 阶段 | 状态 | 完成标准 |
|---|---|---|
| M9-1 依赖与存储边界 | 已完成并验证 | DuckDB JDBC 2.0.1.0 可离线构建；存储接口抽取后旧行为回归通过 |
| M9-2 DuckDB 实现 | 已完成并验证 | 四类数据入库；重启可查；重复上报不重复；现有上报协议不变 |
| M9-3 迁移与查询 API | 已有源码，部分验证 | JSONL 计数可核对；traceId 聚合、筛选和游标分页正确；单实例指标时间查询可用；旧 API 调用兼容 |
| M9-4 链路、指标与进程页面 | 已有源码，部分验证 | 遵循视觉和指标语义规范；真实浏览器验证顶部摘要、Call Tree/Call Map、左树与右侧详情/瀑布联动、指标图表和分享链接；桌面与移动端视觉检查通过 |
| M9-5 验证与收尾 | 部分验证 | 接收规模、备份恢复、WAL 和既有 E2E 已实测。持续混合负载、迁移中断和坏行专项测试待补 |

### 4.3 实施前置条件

- 已使用 Maven Central 的 `org.duckdb:duckdb_jdbc:2.0.1.0`：主 jar 81,315,067 字节，SHA-256 `3f55cea5cac918c8b4f0519be019f2323fffbdc482dfcd5f73f54189ba9ad5ce`，POM 无额外运行时依赖。
- 已核对驱动 class major 52（JDK 17 可加载）和 `libduckdb_java.so_windows_amd64`，真实 JDBC `SELECT 42` 通过。
- Maven 实际仓库是 `D:/maven/repository`，不是 `$HOME/.m2/repository`；两处均放入同一校验构件，前者用于依赖解析，后者用于现有显式组装脚本。`bash scripts/build.sh` 已离线通过。
- 不改用 H2、SQLite 或其他数据库；后续环境需按相同坐标、来源和哈希准备离线依赖。

### 4.4 M9-1 存储边界验证

代码完成与构建/端到端验证分开记录：

- 代码完成：`TelemetryStore`、`TelemetryType`、DTO、`MemoryJsonlStore` 和旧 `Store` JSON 适配层；未新增依赖，未修改上报协议和页面。
- `bash scripts/build.sh`：通过，输出 `build ok; agent assembled at dist/agent`。
- `java -cp "agent-core/target/agent-core.jar;bridge/target/bridge.jar;dist/agent/lib/asm-9.7.1.jar" mini.apm.agent.selftest.SelfTest`：通过，输出 `SELFTEST PASS`。
- `node --check node-agent/mininode.js`、`node --check node-agent/demo/app.js`：通过；Python 全部 `.py` 文件 AST 解析通过。
- 使用临时 Python 脚本启动新构建的 collector 于 `127.0.0.1:17070`，执行真实 gzip HTTP 上报和查询：响应外壳、跨服务 trace 详情、指标、进程、控制台和 404 均通过。
- 旧行为回归：重复 trace 仍重复、重复进程注册仍在内存中替换；`traces/metrics/processes/events.jsonl` 分别为 3/2/2/1 行。重启后查询为空且 JSONL 哈希不变，证明本轮没有提前实现 DuckDB 或重启恢复。
- 回归脚本首次因根 `target/` 不存在而未启动，第二次把 404 纯文本误按 JSON 解析；修正测试脚本后全部通过，未据此修改生产行为。临时脚本、数据和日志已清理，原有 7070、8081–8084 进程未重启。
- 本轮没有探针或跨服务传播代码变化，未重新执行 Node → Java → Java、Python → Java → Java 全链回归；DuckDB 幂等、持久恢复和 JSONL 迁移仍属于 M9-2/M9-3，未标为已验证。

### 4.5 M9-1/M9-2 DuckDB 实施与验证

**代码与依赖完成：**

- 父 POM 固定 `duckdb.version=2.0.1.0`，collector 新增 `org.duckdb:duckdb_jdbc`，`scripts/build.sh` 显式组装 jar。
- 新增 `DuckDbStore`、`StorageException`、`JsonSupport`；schema 包含 traces、spans、metrics、events、processes、schema_meta 和 migration_state。
- 写入使用容量 10000 的有界队列、单写线程、500 条/200ms 批量和 10 秒等待；HTTP 在事务提交后返回 200，格式错误 400，存储/队列错误 503。
- trace 与 spans 同事务，重复内容幂等，冲突内容报错并回滚；指标按名称和规范化标签哈希去重，事件按规范载荷哈希去重，进程注册更新最后见到时间。
- 查询使用独立连接；`Store` 默认委托 DuckDB，`Store.memoryJsonl` 仅保留显式旧实现入口。新增 `GET /api/events`，旧 traces/metrics/processes 响应外壳保持。
- 正常停止先停止 HTTP，再 flush 写队列并关闭连接；第二收集端打开同一文件会失败。

**实际验证：**

- `bash scripts/build.sh`：最终代码通过，输出 `build ok; agent assembled at dist/agent`。
- `SELFTEST PASS`、Node.js 语法检查、Python AST 解析：通过。
- 真实 JDBC `SELECT 42`：`DUCKDB JDBC NATIVE PASS`。
- 独立端口真实 gzip HTTP：四类上报和查询、控制台、400/404/503 通过；重复 trace/span/metric/event 不重复，冲突返回 503 且原数据不变。
- 同批一个冲突使两条写入都回滚；20 个并发指标写入和并发查询通过，未出现锁错误。
- 第二收集端锁冲突、收集端停止/重启后四类数据恢复、原 JSONL 哨兵文件不变和无默认双写均通过。
- 真实 `smoke-node → smoke-stock`、`smoke-py → smoke-stock` 各为正确的 5 个 span（ENTRY、HTTP EXIT、Java ENTRY、两个 JDBC），父子关系和时间顺序正确；JVM、Node.js、Python 指标及进程注册在重启后仍可查询。
- 此阶段原有 7070、8081–8084 服务未重启，完整 8-span 链随后在 4.6 补齐；M9-5 仍需在全量验收中复跑。M9-3 JSONL 导入和迁移计数尚未实施，不能标为已验证。
- 失败与修正：curl 的 Windows 证书吊销检查不可达后改用 Python HTTPS；初版原生库检查误按 `.dll` 后缀，实际为 `.so_windows_amd64`；初次构件放入 `$HOME/.m2` 后发现 Maven 实际仓库为 `D:/maven/repository`；构造器多余 IOException catch 和临时测试脚本的变量/Windows 文件读取问题均已修正。最终验证通过，临时脚本、数据库和日志已清理。

### 4.6 正式服务重启与浏览器检查

- 执行 `bash scripts/stop-all.sh`、`bash scripts/start-all.sh`，当前 7070 收集端使用真实 `data/mini-apm.duckdb`。四个原 JSONL 在重启前后 SHA-256 一致，生成真实数据后再次核对仍一致。
- 首次启动发现 DuckDB 初始化慢于探针启动，Java/Node 注册出现 `Connection refused`。已在 `scripts/start-all.sh` 加入最多 60 秒的 `/api/processes` 就绪等待，未就绪则不启动演示进程；`bash -n scripts/start-all.sh` 和再次完整重启通过，demo-order、demo-stock、node-demo、py-demo 均成功注册。
- 生成正常、`?slow=1`、`?fail=1`、Node → order → stock、Python → order → stock 请求。两条跨语言链均为正确的 8 个 span，EXIT/ENTRY/JDBC 父子关系和时间顺序正确；异常、慢请求及 JVM/Node.js/Python 指标均可查询。
- 本次跨语言 traceId：Node `6f8c89a0984fb140cadf623ba636bb9b`，Python `2f2fd1bfc14348298d99bb79b3804ae5`。
- 使用内置真实浏览器打开 `http://127.0.0.1:7070/`：服务表和链路列表正常，展开 Node trace 显示 8 个 span；点击“刷新”后指标加载成功，选择 `jvm.heap.used` 显示 74 点折线图。浏览器保留在指标图表视图。
- 当前仍是原单页：首次 `Promise.all` 加载存在指标请求早于服务列表的竞争，首次进入可能需要手动刷新；该问题纳入 M9-4 页面改造，本轮未改页面，也未将 M9-4/M9-5 标为完成。


### 4.7 告警值班闭环（2026-12-10）

- **实现及变更文件**：`collector/.../storage/DuckDbAlerts.java` 实现持续越线去重、确认幂等、有数据才恢复、规则失效关闭和精确阈值比较。`DuckDbStore.java` 增加 schema v1 → v2 事务升级。`TelemetryStore.java`、`Store.java`、`CollectorMain.java` 透传状态和分页游标。`www/index.html` 增加生命周期、触发窗口定位、移动端卡片和全局待确认数。`AlertLifecycleCheck.java` 增加旧库升级和跨窗口回归。
- **构建**：macOS arm64、JDK 21、Maven 3.8.8。默认 Maven 缓存 `/opt/repository` 不可用，用户缓存缺 DuckDB。核对随项目组装的 JDBC SHA-256 与 4.3 一致，复制到本机用户 Maven 缓存后，执行 `MAVEN_OPTS="-Dmaven.repo.local=$HOME/.m2/repository" bash scripts/build.sh`，离线全工程通过。以下命令均在主工程运行。
- **自测**：`java -cp 'agent-core/target/agent-core.jar:bridge/target/bridge.jar:dist/agent/lib/asm-9.7.1.jar' mini.apm.agent.selftest.SelfTest` 输出 `SELFTEST PASS`。`java -cp 'collector/target/test-classes:collector/target/collector.jar:collector/target/lib/*' mini.apm.collector.storage.AlertLifecycleCheck` 输出 `ALERT LIFECYCLE PASS`。验证旧库重复事件归档、失效规则、缺测、跨窗口持续越线、重复确认和重启后保留空规则集。
- **真实 HTTP**：在独立数据目录启动 `mini.apm.collector.CollectorMain 19746 <临时目录>`，通过 gzip 上报向 29 个服务写入测试链路，重复写入同一链路。验证首次触发、连续评估、重复确认、恢复、恢复后重触发、过期确认、全局数、25+4 分页无重叠及空筛选。重复确认保留首次确认时间。
- **重启**：停止并重新启动独立收集端后，60 条告警的字段、状态、规则和全部表计数一致。停用后现有告警关闭，重新启用并评估后可再次触发。首次在运行中重新打包时一次状态请求超时；另一次取快照后后台仍在评估，重启前后多出 1 条。改用最终 jar、在独立收集端主动完成评估并紧接着取快照/停止，重启验证通过。
- **真实浏览器**：Chrome 1440×960、390×844。验证状态筛选、上一页/下一页、事件确认、立即评估、新建规则、已恢复事件跳转至原服务触发窗口并打开链路详情。浏览器模拟 503 后重试成功，移动端事件卡片无整页横向溢出。桌面检查发现触发值小数过长和表头折行，调整显示精度、单位和列标题后复验。
- **真实探针**：临时复制探针并指向 19746，确认 8081–8084 空闲后启动演示。Node → order → stock 和 Python → order → stock 各采到 8 个 span，各含 3 个 JDBC、2 个 HTTP EXIT，父子服务归属和起始时间顺序通过。M1 可见性、四服务指标、慢请求和异常请求通过。首次测试脚本误将 Python 返回体当作 Node 格式，按实际返回字段修正后通过。
- **JSONL 兼容**：抽取四个历史文件各一行至临时目录，连续两次执行 `mini.apm.collector.storage.JsonlMigrator <临时目录>`。第一次每类导入 1 行，第二次每类跳过 1 行，两轮失败数均为 0。用 `shasum -a 256 -c` 核对原文件与样本哈希，各自保持一致。
- **待验收**：本轮覆盖单收集端；M9-3 的迁移坏行/断点和 M9-5 的 5 万 trace、40 万 span、查询 P95 等仍需专项测试，未部署到生产环境。

### 4.8 接收性能、生产参数与 Java 异常片段（2026-12-10）

- **实现**：`DuckDbStore.java` 复用写入语句，默认合批从 200 ms 调为 10 ms，新增队列、事务与 WAL 统计。 `CollectorMain.java` 增加有界 HTTP 等待队列、解压后大小限制、生产启动参数和拒绝计数。`DuckDbQueries.java` 用一条 SQL 获取选中的指标快照与所有指标点。`AgentConfig.java`、`Tracer.java` 增加可关闭异常正文的开关。`scripts/benchmark-ingest.py` 可复跑 HTTP 接收和查询基线。部署与日志样例见 [production-ingest.md](production-ingest.md)。
- **构建**：macOS arm64、10 逻辑核心、24 GiB，JDK 21、Maven 3.8.8。执行 `MAVEN_OPTS="-Dmaven.repo.local=$HOME/.m2/repository" bash scripts/build.sh`、`mini.apm.agent.selftest.SelfTest`、`mini.apm.collector.storage.AlertLifecycleCheck`，均通过。
- **同配置接收对比**：`python3 scripts/benchmark-ingest.py --requests 480`，优化前 jar 和最终 jar 分别运行。8 个客户端、每条 8 个 span、32 条预热，吞吐 28.82 → 220.01 条链路/秒，HTTP P95 284.62 → 38.76 ms，两轮 HTTP 错误为 0。首版优化后的中间结果为 221.63 条/秒、38.41 ms。统计包含实际 gzip HTTP 读取及等待事务提交，行数按 API 回读。
- **首次规模基线**：`MINI_BIND_ADDRESS=127.0.0.1 MINI_HTTP_WORKERS=32 MINI_DUCKDB_THREADS=4 MINI_DUCKDB_MEMORY_MB=2048 MINI_DUCKDB_TEMP_LIMIT_MB=4096 python3 scripts/benchmark-ingest.py --requests 50000 --warmup 0 --workers 32 --query-baseline`。50,000 条链路对象、400,000 span 全写入，217.75 条链路/秒，HTTP P95 201.17 ms。另写入单实例每 5 秒一组、每组 3 点的 24 小时指标（17,280 组）。查询各测 30 次，列表 33.72 ms、详情 34.16 ms、1 小时指标 591.75 ms，单位均为 P95。指标查询超过 500 ms，随后移除逐快照查询。
- **最终同规模复测**：50,000 条链路对象、400,000 span 全写入，222.00 条链路/秒，HTTP P95 196.52 ms，HTTP 错误为 0。指标同为单实例 17,280 组，每组 3 个点。停止写入后对每类查询测 30 次，列表 P95 32.60 ms、详情 P95 14.37 ms、1 小时指标 P95 13.98 ms，三项均达到 500 ms 的本地目标。
- **HTTP 和事务**：测试 gzip 上报、重复幂等、格式与字段类型错误返回 400、纯文本与 gzip 解压超限返回 413、独立进程文件锁。同事务冲突全批回滚，随后重试并验证去重。队列刻意设为 1 时，64 次突发请求中 53 次提交、11 次 503，响应带 `Retry-After`，拒绝计数和实际入库数量一致。JDBC 查询确认配置的 2 个线程、512 MB 内存和 1024 MB 临时文件限制生效。
- **数据和异常**：独立测试实例采集真实 Node → Java → Java 和 Python → Java → Java 链，各 8 个 span。慢请求、异常请求、类隔离及三种运行时指标正常。HTTP 500 的 Java 异常类型、cause 和调用帧正常，测试标记没有进入关闭正文模式的异常字段。指标接口验证实例隔离、含边界的起止时间、缺失语言、快照条数与截断标记。
- **恢复和迁移**：正常停机后从单独复制的数据库恢复，四类数据及异常链路回读一致。强制终止独立测试进程后重启，WAL 回放恢复已返回 HTTP 200 的事件。抽取四类原 JSONL 各一行，首次导入每类 1 行，复跑每类跳过 1 行，四个原文件 SHA-256 保持一致。
- **测试修正**：临时编译演示类时补上 Spring 读取参数名所需的 `-parameters`。异常采样改为匹配业务请求，排除二次分发的 `/error`，并给 Node 的毫秒时间戳留出窗口边界余量；修正后复验通过。
- **验证边界**：生产配置为起始建议，持续高并发混合读写、客户真实流量、采样前指标、探针对业务 P99 的影响、真实生产部署和成套应用日志接入仍需独立验收。

### 4.9 Quack 可选后端 PoC（2026-12-10）

- **设计与实现**。内嵌 DuckDB 保持默认，显式设 `MINI_STORAGE_BACKEND=quack` 开启独立写入和读取会话。新增 `QuackJdbc`、`QuackBatch`、`QuackServerMain` 和 `scripts/benchmark-quack.py`。更新 `CollectorMain` 的存储配置、`DuckDbStore` 的事务与会话管理、`DuckDbAnalytics` 的远端状态统计。固定 SQL 模板按参数类型编码，字符串使用 UTF-8 十六进制。四类遥测按表分段提交，检查幂等键和冲突内容。写入 HTTP 200 仍在远端提交后返回。Collector 下次请求重建失效会话，并在故障时向上报方返回带 `Retry-After: 1` 的 503。
- **兼容性修正**。JDBC 2.0.1.0 的 Quack 连接执行 DML 时以结果集返回更新数量，原 `executeUpdate()` 在 schema 升级阶段报错。适配后通过规则新增、更新、删除和重复删除的实际 HTTP 检查。Unicode、引号、反斜杠、问号、结构化标签、远端参数筛选和提交后回读均通过。复报相同数据保持行数，冲突导致回滚，先写入的临时链路摘要也被撤回。
- **恢复实测**。强制终止独立 DuckDB，原 Collector 的读写均返回 503。以原文件重启存储后，同一 Collector 新建读写会话各一次，已确认提交的数据全部恢复。失败请求重发成功，再重放已确认请求仍只有一份。单独重启 Collector、远端文件锁和已有数据回读也通过。
- **双进程压测**。运行 `python3 scripts/benchmark-quack.py --extensions /tmp/mini-apm-quack.J4d7ap --requests 10000 --workers 16`。16 个客户端持续 42.61 秒提交 10,000 条链路和 80,000 个 span，合为 625 个写入批次，吞吐 234.67 条/秒，写入 P95 为 75.80 ms，并行链路列表查询 P95 为 12.15 ms。断线恢复后的计数为 10,001 条链路和 80,008 个 span。再发送并重放一条解压后 799,342 字节、1,200 个 span 的链路，成功跨分段写入，最终为 10,002 条链路和 81,208 个 span。
- **内存实测**。本机 10 个逻辑核心、24 GiB，Collector JVM `-Xmx256m`，存储 JVM `-Xmx128m`，存储端 DuckDB `memory_limit=256MB`、2 个引擎线程。压测全程约每 100 ms 采样 RSS，共 429 个采样点。Collector 峰值 211.08 MiB，存储进程峰值 258.08 MiB，同一采样点的合计峰值 430.12 MiB。
- **独立回归**。用 `MAVEN_OPTS="-Dmaven.repo.local=$HOME/.m2/repository" bash scripts/build.sh` 离线构建，`SelfTest` 和 `AlertLifecycleCheck` 均通过。默认内嵌模式执行 `python3 scripts/benchmark-ingest.py --requests 480`，480 条测量请求零 HTTP 错误。临时执行两次 `JsonlMigrator`，四种样本各导入 1 条后各跳过 1 条，原 JSONL 和样本全部通过 SHA-256 校验。
- **真实探针**。独立测试端口接收 Node → Java → Java 和 Python → Java → Java，各 8 个 span，跨服务父节点、JDBC 数量和时间顺序正确。真实慢请求、HTTP 500 异常堆栈和三种运行时指标均可回读。已有 7070 演示使用的进程与数据未切换。
- **试点边界**。DuckDB v2.0.1、官方签名扩展、JDK 21，本机 macOS arm64 回环双进程验证。跨主机 TLS、网络黑洞、提交响应丢失和 Linux 容器长时间负载待单独验收。启动方式见 [Quack 试点](production-ingest.md#quack-试点)。

### 4.10 Rust Collector PoC（2026-12-10）

- **设计与实现**。在 `mini-apm/collector-rust/` 增加独立 Cargo 工程。入口用 Axum 和 Tokio，存储通过 `duckdb-rs` 连接同版本 DuckDB。内嵌模式使用 Appender 和暂存表，读写各用一个连接，共享同一原生实例。Quack 读写使用独立会话。四类 gzip JSON 上报、链路、指标、进程、事件、总览、拓扑、告警与管理 API 沿用现有契约。编译时直接打包原控制台 HTML。更新 `scripts/benchmark-quack.py` 供两种 Collector 和后端复用。
- **构建**。macOS arm64，Rust 1.96，DuckDB v2.0.1 官方 arm64 共享库。发布归档 SHA-256 为 `d71e4800350f1135bc3f80a2e5cbcc01e199ca03759edf5a376db308b514b341`，与官方发布记录一致。运行 `cargo build --release --locked --offline`、`cargo test --release --locked --offline` 、`cargo fmt --check` 和 `cargo clippy --all-targets --no-deps -- -D warnings`，两个针对远程绑定与 JSON 规范化的单测通过。Java 探针 `SelfTest` 通过。内嵌首轮曾发现读写分别打开文件时读端看不到新提交，改为在同一原生实例上克隆读连接后复验通过。
- **负载**。四组顺序运行 `python3 scripts/benchmark-quack.py --backend <embedded|quack> --requests 10000 --workers 16`。Rust 组加 `--collector-bin collector-rust/target/release/mini-apm-collector`，Quack 组加 `--extensions /tmp/mini-apm-quack.J4d7ap`。每条链路 8 个 span，写入同时轮询链路列表。写入端共用 10 ms 合批窗口，数据库配置为 2 引擎线程和 256 MB 缓冲管理器上限。Java 和 Rust 的 Quack 组共用同一个 Java 启动器和同版本的存储端。RSS 峰值每约 100 ms 抽样，覆盖启动、负载和恢复。

| 模式 | Collector | 链路/秒 | 写入 P95 ms | 链路列表 P95 ms | Collector RSS MiB | 独立 DuckDB RSS MiB | 同时合计峰值 MiB |
|---|---|---:|---:|---:|---:|---:|---:|
| 内嵌 | Java | 232.66 | 85.60 | 11.52 | 290.38 | — | — |
| 内嵌 | Rust | 612.62 | 32.31 | 10.89 | 195.80 | — | — |
| Quack | Java | 233.45 | 75.23 | 12.51 | 228.17 | 288.08 | 464.14 |
| Quack | Rust | 240.58 | 69.59 | 10.46 | 87.50 | 245.80 | 309.44 |

- **恢复与迁移**。双进程组强停 DuckDB 后，原 Collector 的读取和上报均返回 503，上报带 `Retry-After: 1`。重启同一个 DuckDB 文件后，原 Collector 的读、写各创建一个新会话。重发故障期请求成功，重放已提交请求没有重复入库。内嵌两组强停重启后也回读出 10,001 条链路、80,008 个 span。各组追加并重放 1,200 span 大链路后共 10,002 条链路和 81,208 个 span。Java 导入器抽样各导入一类 JSONL，重复导入各跳过一行。Rust 打开同一份迁移结果并重放，行数相同，四个原 JSONL 与样本 SHA-256 保持一致。
- **实际界面与探针**。真实 Node → Java → Java 和 Python → Java → Java 分别得到 8 个 span，父子关系、JDBC span 和时间顺序通过。Java 慢请求、真实 HTTP 500 堆栈、三种运行时指标、告警评估与确认/关闭、链路筛选、游标翻页 API、404 状态和控制台桌面/移动宽度通过验证。此轮发现 Java 探针在容器设置最终状态前记录了 200，修复和复验见 4.11。
- **运行状态**。独立 Rust 实例运行于 `127.0.0.1:7072`，使用 `data/collector-rust/mini-apm.duckdb` 和隔离测试产生的真实演示数据。原 7070 Java 实例仍提供服务。跨主机 Quack TLS、Linux 容器内存上限、长时间压力和网络黑洞场景待验收。

### 4.11 Java 探针同步 HTTP 状态与请求日志（2026-12-10）

- **根因与修复**。Tomcat 10.1.41 中，Servlet 把异常抛回容器时响应状态仍为 200，容器在外层调用中设置 500 并分发错误页。`Pointcuts`、`AgentBridge`、`Tracer` 和 `Span` 将 Tomcat 的入口 span 生命周期扩展到 `StandardEngineValve.invoke` 返回，Servlet 拦截保留原异常堆栈。错误分发复用原请求，通用 Servlet 回退遇到未提交响应和向外抛错时省略未知状态。Tomcat 访问日志使用探针写入的 Trace ID、Span ID 请求属性。
- **构建与测试**。执行 `MAVEN_OPTS="-Dmaven.repo.local=$HOME/.m2/repository" bash scripts/build.sh` 和 `mini.apm.agent.selftest.SelfTest`，离线构建和自测通过。首轮跨语言回归发现 Python 出口与 Java 入口有 3 µs 倒序。Java 的墙钟偏移改用 `Instant.now()` 配对单调钟取样后，独立端口真实 Node/Python → Java → Java 各 8 span，父子关系、3 个 JDBC span 和时间顺序通过。200、404、500、慢请求、类加载隔离和运行时指标通过，500 的业务请求只有一个入口 span。
- **7072 核验**。18081 端口的独立演示进程使用更新后的 Java 探针。北京时间 20:40:54 发出 `GET /api/orders/1?fail=true`。客户端、根 span `http.status_code` 和 Tomcat `logs/status-7072.be5dcara/request.log` 都为 500。Trace ID 为 `1c6026a217156d26f5f39f9cabc626d7`，根 Span ID 为 `18dec4c7b3ee6b6d`，访问日志与链路的标识完全相同。异常包含 `ServletException`、`IllegalStateException` 和 `OrderController.java:41`。原 7070 实例未重启。异步 Servlet 完整生命周期和其他容器未做端到端验证。
- **控制台修复**。`index.html` 的原始 JSON 面板现在读取接口返回的 Span，调用树中的父子引用不再导致详情渲染失败。离线重新构建 Rust Collector，正常重启原 7072 数据目录并核对相同链路。浏览器桌面和 390 px 宽度确认摘要 HTTP 500、原始 JSON 与异常栈。独立 55 条数据夹具验证仅错误筛选、下一页和缺失链路提示。默认无筛选入口点下一页后，既有的历史游标状态会使上一页保持禁用，暂沿用原行为。

### 4.12 7072 请求日志关联（2026-12-10）

- Rust Collector 新增 `/v1/request-logs` 批量入口和 `/api/traces/<traceId>/spans/<spanId>/request-logs`，复用字节预算和事务写队列，在 `request_logs` 保存结构化访问日志。按两种 ID 共同匹配已存在的 Span，每次查询最多 50 条。控制台节点区显示请求日志，错误页签同时呈现对应的异常堆栈。`scripts/ship-tomcat-access.py` 读取实际访问日志，收到提交确认后持久化游标。
- 离线 Rust release 构建、格式检查、Clippy 和现有 Rust 单测通过。内嵌及 Quack 的独立实测覆盖 gzip 批量接收、先日志后链路、ID 隔离、重复写入、校验错误和重启持久化。采集脚本通过 503 重试、半行、文件轮换、游标恢复和原始日志不变检查。
- 北京时间 20:54:39 通过独立 Tomcat 发出真实 `GET /api/orders/1?fail=true`。客户端、Span 和 Tomcat 访问日志均为 HTTP 500。Trace ID 为 `f120f0d230657b3e9766d25cf2e4c25a`，Span ID 为 `c637db38ff4a1f36`。源文件为 `mini-apm/logs/request-logs-7072.e87hzsrl/request.log`。在 7072 的桌面和 390 px 视口核实状态码、访问日志和 `OrderController.java:41` 异常堆栈。浏览器验证日志刷新、节点切换、未关联日志提示、错误筛选、下一页和缺失链路提示，上一页禁用的旧问题仍可复现。原 7070 进程继续运行，18081 演示和日志采集继续向 7072 上报。

### 4.13 7072 应用 ERROR 日志关联（2026-12-10）

- Java 探针新增可开关的 Servlet MDC 关联，通过应用类加载器读取 SLF4J。作用域退出恢复进入调用前的 Trace、Span 字段。独立 Tomcat 演示的 `OrderController` 在故障路径写出实际业务 ERROR。应用文件日志采集与现有访问日志采集共用有界读取、批量确认、断线重试和游标逻辑。
- Rust Collector 提供 `/v1/application-errors` 批量入口和 `/api/traces/<traceId>/spans/<spanId>/application-errors`，在 `application_errors` 按事件 ID 去重。受控采集只读取匹配应用包名的 ERROR，将消息限制为 2 KiB，并在既有留存任务中清理。7072 的 Span 节点面板独立显示访问日志、应用 ERROR 与异常堆栈。
- Java 离线构建和 SelfTest、Rust 离线 release、格式检查、Clippy 与单测通过。Logback 的嵌套作用域恢复原 MDC，Node 和 Python 的真实跨语言链路分别保留 8 个 span。内嵌 DuckDB 和 Quack 均通过字段限制、日志先到、ID 隔离、重复写入、冲突回滚和重启回读。采集脚本通过 503 重试、游标恢复、轮换和原始日志保留测试。
- 北京时间 21:13:39 在独立 18085 演示发送 `GET /api/orders/1?fail=true`。客户端、Span 和 Tomcat 访问日志均为 HTTP 500。应用 logger `demo.order.OrderController` 写入 `Order processing failed for order 1`。三个来源的 Trace ID 都为 `503c7c763ee5e3d68c61f6b898bd60d0`，Span ID 都为 `0d933397c415d7b3`。原始文件在 `mini-apm/logs/application-errors-7072.lv1_9bw9/`。桌面和 390 px 移动宽度核实同页展示、刷新、节点切换和空态，列表筛选、下一页及缺失链路提示通过。18085 演示和两条采集进程继续向 7072 上报。共享环境访问控制、业务日志消息脱敏、持续容量和异步上下文还需实际部署验收。

### 4.14 7072 商用试点验收（2026-12-10）

- **实现完成。** `collector-rust/src/auth.rs` 与 `login.html` 增加上报、查询、管理凭据和控制台登录。7072 缺少凭据时拒绝启动。Java、Node.js、Python 探针及访问日志、应用 ERROR 采集脚本支持从文件加载上报凭据。应用 ERROR 在 `redaction.rs` 统一做字段白名单、结构化与文本脱敏，之后才加入写队列。状态接口增加任务深度和字节预算的启动以来峰值。更新了生产参数和 README。
- **构建与回归通过。** 执行 `MAVEN_OPTS="-Dmaven.repo.local=$HOME/.m2/repository" bash scripts/build.sh`，探针 `SelfTest` 通过。Rust 离线 release 构建、`cargo fmt --check`、`cargo clippy --all-targets --no-deps -- -D warnings`、`cargo test` 通过。使用授权探针发出真实 Node.js → Java → Java 和 Python → Java → Java 请求，各为 8 个 span，验证父子关系、时间顺序、正常/慢/异常请求、重放、备份回读和异常栈。四类 JSONL 样本各导入 1 行，二次各跳过 1 行，源样本 SHA-256 保持一致。Rust/Quack 另跑 64 条、8 并发的重连和幂等回归。
- **鉴权通过。** 匿名查询、匿名上报和无效令牌返回 401，角色越权和跨来源浏览器登录返回 403，授权管理请求返回 200。缺令牌启动时未访问库文件。桌面和移动视口验证了无效令牌提示、登录成功后回到原链接、日志刷新、链路过滤、来回翻页、缺失链路提示和退出会话。压测数据库重启后各类行数一致。7072 切换后上一轮真实链路仍能查询。Java 7070 和 8081–8084 未重启。
- **持续压测通过。** 执行 `python3 scripts/benchmark-commercial.py --binary collector-rust/target/release/mini-apm-collector --output /tmp/mini-apm-commercial.0d0Mnt/final-load --seconds 180 --writers 16 --readers 4`。macOS arm64，独立端口、内嵌 DuckDB、引擎内存配置 256 MiB、2 个引擎线程。180.4 秒确认 62,550 条链路（500,400 个 span）、15,636 条请求日志、15,636 条应用 ERROR，链路列表查询 3,184 次。对应 P95 为 39.05、40.27、40.53、38.95 ms，链路吞吐 346.73 条/秒。355 次 RSS 采样最高 356.55 MiB，任务深度峰值 17/512，字节峰值 26,576 B/32 MiB。结束时队列和字节占用均为 0。HTTP 负载错误、拒绝、失败写入和回滚计数均为 0。JDBC 停机独立读库确认 15,636 条 ERROR 的模拟密码和邮箱全部以掩码存储。结果见 `/tmp/mini-apm-commercial.0d0Mnt/final-load/result.json`。
- **真实 500 通过。** 北京时间 21:46:09，向 18085 独立 Spring Boot 演示发 `GET /api/orders/1?fail=true`。客户端、Span 和 Tomcat 请求日志均为 HTTP 500，异常栈包含 `ServletException`、`IllegalStateException` 及 `OrderController` 帧。应用 ERROR 使用测试密码和邮箱校验脱敏。请求日志、异常栈与应用日志按 Trace ID `726683ccb8b6c0bde0a862b05a1f033c` 和 Span ID `1d640c871c52cdd5` 对齐，1440 px 与 390 px Chrome 均可看见。原始日志与回执在 `mini-apm/logs/commercial-7072.5eyot06r/`。18085 和两条采集进程继续向 7072 上报。
- **验收中修正。** 首次真实请求发现查询时重复应用规则会给已有掩码追加右括号，补上幂等规则和单测后重发通过。默认列表的首次分页会因 URL 同时补齐筛选参数而失去上一页游标。共享控制台现在翻页只更新游标。切换时首次重启碰到旧进程正在退出、数据库文件锁尚未释放，待进程结束后恢复成功。
- **待验收。** 当前是回环单租户试点。公网 TLS 入口、身份审计、租户隔离、真实业务峰值与长时间运行仍需现场验证。历史 ERROR 的查询应用掩码，磁盘历史数据按留存策略处理。

### 4.15 7072 HTTPS、双租户与审计（2026-12-10）

- **实现与部署。** `transport.rs` 使用 axum-server 和 rustls 在进程内终止 TLS。7072 必须配置证书、私钥及租户身份，外部绑定要求鉴权和审计。具名上报、查询和管理凭据由 `auth.rs` 绑定到租户及角色。每个租户使用独立 DuckDB 文件、写队列及读取连接。原库和原令牌归入 `default`，`tenant-b` 使用新文件。启动拒绝全局重复令牌、租户文件别名和无效审计文件。旧库停机备份后按原路径启动，历史链路回读一致。
- **TLS 与审计通过。** 客户端验证本机签发 CA 和 IP 主体备用名称。OpenSSL 3 实测 TLS 1.3 和 HTTP/2，明文连接被拒绝。Java 使用独立信任库，Node.js 使用附加 CA，Python 探针及采集脚本增加显式 CA 配置。macOS 系统 Python 的默认 CA 路径在首轮未能信任测试 CA，切换显式配置后复验通过。审计文件记录登录、查询、退出与管理结果和关联 ID，两租户实际执行管理评估均有开始和完成记录。受控 fixture 验证 39 个响应可在审计文件对应，失败登录、越权响应和管理双阶段记录均能核对，审计内容未出现令牌、查询参数、Trace ID 或业务正文。
- **互访隔离通过。** 两租户使用相同 Trace ID、Span ID 和事件 ID 分别上报，均能回读本租户链路与日志。独有链路被另一租户查询时返回 404，两个关联日志列表为空。伪造请求头、查询参数和正文租户字段未改变路由。进程、指标、事件、规则及状态接口保持租户范围。另一租户删除本租户规则时返回 404，原规则回读存在。桌面与 390 px Chrome 通过登录、深链接、互访、退出测试。
- **十分钟持续压测通过。** 执行 `python3 scripts/benchmark-tenants.py --binary collector-rust/target/release/mini-apm-collector --output logs/tenant-acceptance.LyAcJ6/final-load --seconds 600 --writers 16 --readers 4`。在独立 HTTPS 端口运行 600.26 秒，确认 178,398 条链路、1,427,184 个 Span、44,602 条请求日志、44,602 条应用 ERROR、10,003 次列表查询及 120 次管理评估。对应的链路、请求日志、应用 ERROR、列表、管理 P95 为 45.56、45.47、46.98、59.63、168.15 ms。链路吞吐 297.20 条/秒。1175 次 RSS 采样最高 607.00 MiB。两个租户的队列深度峰值均为 9/256，字节峰值均为 13,288 B/16 MiB，结束均归零。压测请求零失败、写入零拒绝、事务零回滚。压测及前置校验写入 10,290 条审计记录。两租户重启后行数均一致，审计继续追加。
- **真实 500 通过。** 北京时间 22:04:30 分别向 18085 和 18086 发实际 Spring Boot 异常请求，两个租户均在 7072 核对 HTTP 500、Tomcat 请求日志、`IllegalStateException` 堆栈与应用 ERROR。 `default` Trace ID `c76b2d2adb61b87ed4e62ece632b2008`、Span ID `89ea36aedc26e1ce`，`tenant-b` Trace ID `cfef0b082a41fd6941b4299f95145800`、Span ID `304232b7fb53854d`。两次跨租户详情查询均返回 404，关联日志为空，并在审计文件中核对租户与状态。复验和原始日志见 `mini-apm/logs/tenant-acceptance.LyAcJ6/`。
- **回归与边界。** Rust 离线 release、格式检查、Clippy、单测和 Java Agent SelfTest 通过。Node.js → Java → Java 与 Python → Java → Java 经 HTTPS 上报均得到正确的 8 个 Span。Quack 单租户重连、重试和大链路样本通过。四类 JSONL 样本各导入一行并在复跑时各跳过一行，原始文件与样本的 SHA-256 均保持一致。本机 7072 使用测试 CA，两演示和采集进程继续运行。多工作日真实流量、正式证书轮换与集中防篡改审计仍待部署验收。

### 4.16 7072 热轮换、集中审计与 24 小时验收（2026-12-11）

- **实现。** `transport.rs` 增加托管证书目录的热加载，并兼容固定证书和私钥配置。`publish-tls-bundle.py` 验证证书链、目标名称、用途、剩余寿命与私钥，完成后原子发布。`archive-audit-s3.py` 通过 S3 COMPLIANCE Object Lock、条件创建、SHA-256 段链及已确认游标支持集中存储和完整性检查。
- **恢复与短测。** Samsung 卷重新挂载后，旧进程仍持有失效文件句柄。备份两租户的数据库及 WAL 后终止占用 7072 的旧进程，原目录恢复并回读两条历史链路。03:28:53 在 7072 使用同一测试 CA 发布新叶子证书。两个租户各完成 41 次新连接查询和 41 次既有 TLS 连接上报，分别有 33 次新连接查询使用新证书。零失败，Collector PID 保持 98387。随后两个实际 Spring Boot 请求均返回 500，状态码、访问日志、异常栈和应用 ERROR 对齐。短测回执为 `mini-apm/logs/rotation-7072.mwlT0F/smoke-500s.json`。
- **验证。** Rust 离线 release、格式检查、Clippy 与单测通过。独立 TLS 夹具验证了错误候选回退和旧连接保持。审计归档本地夹具验证了响应丢失、断点恢复、条件创建、拒绝不符保留策略、摘要校验、待归档记录被修改时拒绝推进和已归档段链校验。真实外部存储还未配置。尝试使用独立容器复验时，现有 Docker 存储返回只读文件系统，未重启 Docker。
- **24 小时运行中。** 03:27:48 启动 `benchmark-rotation-soak.py --seconds 86400 --rotate-after 43200 --rate-per-tenant 12 --sample-seconds 10`，使用独立端口、数据目录和本地测试 CA。两租户各两路写入、两路查询。计划于 12 月 11 日 15:27:48 发布第二张证书，12 月 12 日 03:27:48 结束后自动触发两个租户的真实 500 复验。进度在 `mini-apm/logs/rotation-7072.mwlT0F/soak-24h/progress.json`，结果与收尾日志将在对应目录生成。当前进度为运行中。
- **正式环境前置。** 需要正式域名、证书链和受保护的私钥路径，以及集中 S3 桶、区域、预期账户和写入身份。现有 7072 以测试 CA 运行，正式证书接入与外部 WORM 桶写入、回读和保留策略验收等待目标环境配置。

### 4.17 OTLP/HTTP Traces 与 Logs（2026-12-11）

- **实现。** Rust Collector 可配置独立的 HTTPS OTLP/HTTP 入口。接收 Protobuf、OTLP JSON 与 gzip，复用凭据绑定租户、解压限制、队列及事务确认。支持分段 Span、关联的 HTTP 请求日志和应用 ERROR、FATAL。部分拒绝通过协议响应返回。链路和租户报告数保持不同 Trace ID 的计数语义，概览及告警把子片段和请求入口分开统计。
- **验证。** 离线 Rust release 构建、格式检查、Clippy 和测试通过。通过 Python OpenTelemetry HTTP Exporter 1.41.1 发出实际 HTTP 500。独立控制台中，Trace ID `8f3c9cccffddc7537640aceb8f11dbe4`、Span ID `fd49bc1a83d4f905` 的请求日志、异常栈和应用 ERROR 对齐。桌面 1440 px 和移动 390 px Chrome 均通过。JSON 分片乱序和重放不增加 Span，另一租户查询为 404 且日志为空。匿名、角色越权、编码错误、部分拒绝与解压超限均核对。直接读取停机后的 DuckDB 核对落盘条数、掩码及测试密码未出现。旧协议的 Node.js → Java → Java 和 Python → Java → Java 各得到 8 个正确 Span，200、404、500、慢请求、指标和重启回读通过。四种原始 JSONL 的哈希一致，迁移样本首次各导入一行，复跑各跳过一行。
- **短测。** 相同的 1,000 条链路、每条 8 个 Span、16 并发，HTTP gzip JSON 写入 789.89 条/秒、P95 21.92 ms、累计 314,026 B。OTLP/HTTP gzip Protobuf 写入 764.99 条/秒、P95 22.46 ms、累计 237,851 B。两组无拒绝或写入错误。本机短测用于对照编码与当前接收路径。
- **运行边界。** 7072 与 24 小时压测进程沿用启动时的构建。独立验证进程同时监听 4318 接收与 57240 查询。接收 Metrics、gRPC 与通用日志索引待实施。

### 4.18 OTLP/HTTP Metrics 与混合写入验收（2026-12-11）

- **实现。** `otlp_metrics.rs` 接收标准 Gauge、Sum 和显式 Histogram。独立 OTLP/HTTPS 入口沿用上报鉴权、租户和字节限额。解码完成后释放解码配额，入队等待由写队列限额管理。`otlp_metric_points` 纳秒去重，`/api/metrics` 合并旧指标与 OTLP 指标，保留桶计数和时间性。共享控制台显示标准 JVM 堆内存、线程、CPU、HTTP 请求数、平均耗时和 P95 桶上界。
- **标准 SDK 与界面。** `check-otlp-metrics.py --otlp-port 14318 --keep` 使用 OpenTelemetry Java Agent 2.34.0 和 JDK 21。真实 GET 返回 8 次 200、5 次 500，逐状态的请求数与查询和图表一致。桌面 1440 px、移动 390 px 的 Chrome 核对了堆内存原始字节值、每周期请求数及 P95 桶，图例和键盘交互通过。两个租户分别写入相同的指标键，互相不可见。JSON gzip 样本重放保持 3 点，同一毫秒的两个纳秒点均保留。内嵌 DuckDB 重启后 7 个快照原样回读。独立 Quack 用显式直方图验证了写入、查询和重试去重。
- **回归。** `cargo build/test --release --locked --offline`、`cargo fmt --check`、Clippy、浏览器脚本和 Java Agent SelfTest 通过。Node.js → Java → Java 与 Python → Java → Java 旧上报各保留 8 个 Span，真实 500 的状态、访问日志、异常堆栈和脱敏 ERROR 对齐。JSONL 四种样本首次各导入一条，复跑各跳过一条，原文件与样本 SHA-256 复核一致。单租户测试的 Quack 回执在 `mini-apm/logs/otlp-quack-h866de9p/result.json`。
- **混合负载。** `benchmark-otlp-mixed.py --seconds 120 --concurrency 16 --http-workers 16 --batch 16`。120.039 秒内，208,000 Span、208,000 应用日志、221,000 指标点，合计 5,306.61 条/秒。上报 P95 整体 67.13 ms，分信号为 67.11、67.07、67.24 ms。39,000 个批次全部确认，两租户实存数准确。两租户队列峰值均为 9 批和 44,245 B，结束后清零，写入拒绝和回滚均为 0。Collector 采样 RSS 峰值 485.72 MiB。回执在 `mini-apm/logs/otlp-mixed-072549/mixed.json`。
- **容量边界。** 原实现会持有解码配额直到事务确认，默认 8 个全局配额两租户各 4 个。缩小持有范围后保留默认值，在同样的 16 写并发下做 20 秒对照仍出现 90 次 503，写队列零拒绝且成功批次全部落库。记录在 `mini-apm/logs/otlp-mixed-default-072804/mixed.json`。本次 120 秒验收采用 16 个全局解码配额。
- **运行。** 独立演示实例在 14318 接收、59302 提供控制台，证书由本地测试 CA 签发。真实 JVM 查询、链路日志回归和重启回读回执在 `mini-apm/logs/otlp-metrics-072101/metrics-result.json`。7072 当前运行版本及 24 小时轮换任务按原部署继续运行。ExponentialHistogram、Summary 和 gRPC 待支持。


### 4.19 默认解码配额的突发上报与换证复测（2026-12-12）

- Rust Collector 的旧协议和 OTLP 上报共用每租户的有界等待。默认两个租户各有 4 个解码槽位，另有 4 个等待席位。获得槽位后才收取请求体，等待超过 100 ms 或席位已满时返回 503。状态接口在 `decode` 中报告活跃、等待和拒绝数。实现见 `collector-rust/src/main.rs`、`otlp.rs`，压测脚本同时保存解码和写队列计数。
- 使用 `benchmark-otlp-mixed.py --seconds 120 --concurrency 16 --http-workers 8 --batch 16` 测得 41,817 个批次，683,011 条记录全部落库。5,685.92 条/秒，上报 P95 59.19 ms，采样 RSS 峰值 486.89 MiB。默认租户与 tenant-b 分别有 3,866 和 3,305 次短暂等待，拒绝均为零，写队列峰值为 8 和 9 批，结束后均清空。回执在 `mini-apm/logs/decode-default-20261212-133731/mixed.json`。4.18 的默认配额对照在 20 秒内有 90 次 503，两轮持续时间不同。
- 执行 `cargo fmt --check`、离线 release 构建、单测与 Clippy。专门覆盖等待席位已满、超时、取消和容量回收。`check-otlp.py` 复验了 SDK 真实 500、脱敏及租户隔离。7072 恢复监听，4318 提供 OTLP/HTTPS。两个 Spring Boot 实例各发一次真实 500，核对状态、请求日志、异常栈、应用 ERROR 及另一租户不可见。回执在 `mini-apm/logs/rotation-retest-0vlf9srf/pre-soak-500s.json`。
- 旧 24 小时运行的最后进度停在 17,954.75 秒，进程已退出，缺少换证与完成回执。保留原目录。新一轮 `benchmark-rotation-soak.py --seconds 86400 --rotate-after 43200` 已在独立双租户实例使用测试 CA 启动，12 月 13 日 01:38:41 计划轮换，13:38:41 计划结束并复验 7072 的真实 500。结果待运行完成，进度文件为 `mini-apm/logs/rotation-retest-0vlf9srf/soak-24h/progress.json`。

### 4.20 大数据量并发查询（2026-12-12）

- Rust Collector 的 `main.rs` 将内嵌 DuckDB 查询改为按租户复用读连接，默认 2 条，可通过 `MINI_QUERY_CONNECTIONS` 配置。`queries.rs` 在链路列表中先按根片段、筛选条件和游标选页，再计算页内链路的统计；候选不足时扩大到完整筛选范围。大窗口指标响应逐快照编码。接口格式和数据表结构兼容。
- 通过 `scripts/fixtures/QueryLoadSeed.java` 生成 150,000 条链路、300,000 个片段、1,200,000 个 Span 和 207,360 个指标点。优化前后各使用同一份已关闭数据库的副本。压测配置为本机单租户 HTTP、32 个查询席位、DuckDB 4 线程、引擎预算 768 MB，客户端持续写入事件，每 250 ms 采样 Collector RSS。
- `benchmark-query-load.py --clients 32 --repeats 200` 的三种查询各 200 次。基线与最终构建的吞吐为 37.89 与 144.91 请求/秒。链路列表 P95 为 899.40 与 295.66 ms，链路详情 894.47 与 276.56 ms，1 小时指标 850.86 与 294.59 ms。随后两客户端查询 24 小时指标 12 次，P95 为 378.14 与 209.31 ms。整轮进程 RSS 峰值 1143.50 与 608.25 MiB。新版有 62 个并行写入的事件，均核对落库，队列峰值 1、结束 0、失败 0。
- `--clients 32 --repeats 25 --wide-clients 32 --wide-requests 64` 单独施压全天原始指标查询。每次返回 8640 个快照、207,360 个点。64 次均成功。P95 从 5291.82 降至 2523.03 ms，两轮进程采样 RSS 峰值为 1507.12 和 662.88 MiB。新版的 71 次事件写入全部落库，写队列峰值 1，结束 0。前后 11 组响应的 SHA-256 一致，包含游标、稀疏错误、参与服务、关键词、空结果、时长及末页。回执见 `mini-apm/logs/query-ab.Ss7768/comparison.json`。
- 构建与回归通过：离线 release 构建、5 个 Rust 单测、Clippy 和 fmt。多片段真根与并列时间戳翻页有专门回归。隔离 HTTPS 实例上 Node/Python 各经两级 Java 服务采到 8 个 Span，500 状态、重复写入、重启恢复与租户隔离通过。标准 OTLP 真实 500 的请求日志、脱敏 ERROR 和异常与链路一致。历史 JVM 指标接口响应 7 个快照、243 个点和保存的 JSON 内容逐项相同。回执见 `logs/query-regress.AIPxeP/result.log`、`logs/query-otlp.Bb5bZQ/run/result.json`、`logs/query-ab.Ss7768/jvm-replay/result.json`（相对主工程）。本次性能数据来自内嵌 DuckDB 短时测试。千万级数据、Quack 并发查询、生产 TLS/审计开销和长时间查询容量待测。本轮未替换 7072。

### 4.21 全天指标查询编码与发布前复验（2026-12-12）

- Rust 指标接口在 `collector-rust/src/queries.rs` 使用固定字段反序列化快照和指标点。普通字符串借用数据库返回的行文本，标签与 OTLP 元数据仍可嵌套。新增回归覆盖转义字符、缺省语言、空直方图数值和超过 JavaScript 安全整数的桶计数字符串。
- 使用 4.20 的同一份夹具，对上一轮最终二进制和本轮选定实现各执行三次 `benchmark-query-load.py --clients 32 --repeats 200 --wide-clients 32 --wide-requests 64`。每轮持续写入事件并发出 600 个混合查询及 64 个全天查询，每个全天响应有 207,360 个原始点，13,538,949 字节。三轮各自 P95 的中位数，全天窗口从 2333.24 降至 1671.20 ms，列表从 216.30 降至 210.03 ms，详情从 203.79 降至 197.14 ms，1 小时指标从 207.35 降至 202.49 ms。混合吞吐中位数从 165.21 升至 171.58 请求/秒。每轮 RSS 峰值的中位数从 629.17 升至 673.06 MiB，新版三轮观察到的最大值为 682.72 MiB。新版 280 次并行写入均核对落库，各轮队列峰值 1、结束 0、写失败 0。
- 新旧 11 类响应摘要完全相同。压测脚本增加 `--reference`、全天查询吞吐及响应字节数。候选的 SQL 数组编码及缩短内部字段名的实现均测到超过 1 GiB 的 RSS 峰值，最终选用保留原 SQL 的固定字段编码。对照回执位于主工程 `logs/query-encode.mTTgLa/verified-comparison.json`。
- 执行离线 release 构建、6 个 Rust 单测、fmt、Clippy 全目标检查。隔离 HTTPS 双租户验证标准指标写入、重试去重与查询隔离；实际 HTTP 500 的请求日志、异常和脱敏应用 ERROR 与 Trace/Span 对齐。复制历史 JVM 测试库回读 7 个快照、243 个指标点，与保存的响应一致。回执位于 `logs/query-encode.mTTgLa/selected/`。查询容量测量为内嵌 DuckDB 本机 HTTP 短测，7072 继续运行原版本。

## 5. M9 已确定的边界

- 默认由 Collector 内嵌 DuckDB，文件为 `mini-apm/data/mini-apm.duckdb`。显式配置 Quack 时启动独立 DuckDB 存储进程。
- JSONL 只读导入并保留备份，不默认双写、不自动删除历史数据。
- Java Collector 沿用 JDK HttpServer + Jackson，Rust Collector 使用 Axum + Tokio。两者使用同一份原生 JavaScript/SVG 单 HTML 页面，无 CDN。
- 当前存储边界为 `TelemetryStore` + DTO；旧路由通过 `Store` JSON 适配层默认调用 `DuckDbStore`，`MemoryJsonlStore` 只保留显式旧实现入口，存储实现不得依赖 HTTP 类型。
- 链路列表筛选和分页在 DuckDB 服务端完成，不再只过滤浏览器中的最近 200 条。
- 链路详情保留每个 span 的服务和实例，按 `parentId` 建树，不再仅按时间平铺。
- 链路列表默认 50 条、单页最大 500 条；存储层按 traceId 聚合后分页，第一版不为了总页数执行全量计数。
- 指标页始终选择单个实例；沿用当前已采集字段，不为页面偷偷新增探针指标。Java 展示 JVM，Node.js/Python 只展示各自真实能力。
- 指标与链路通过参与服务/实例和时间窗双向联动；GC 累计值差分必须处理重启重置，缺测不能补 0。
- 性能验收基线为 5 万个 trace 对象、约 40 万个 span，以及单实例 24 小时指标；列表、详情和 1 小时指标查询 P95 目标均小于 500 ms，实测后再校准。

## 6. 后续执行顺序

1. 完成 M9-3 JSONL 只读导入、断点续传、去重、坏行报告和迁移计数，核对原文件哈希不变。
2. 完成 traceId 聚合筛选/游标 API、跨服务详情 DTO、单实例指标时间查询和进程 lastSeen 响应。
3. 完成 M9-4 链路、JVM/多运行时指标、进程页面及双向联动，并用真实浏览器验收。
4. 执行 M9-5 数据量、并发、重启、完整 8-span 跨语言链和全量回归，将结果、失败项和下一步更新到本文。

每个阶段只将已经运行并验证的事项标为完成；文档编写、代码完成、构建通过、端到端通过分别记录，不混用状态。

## 7. 待确认与风险

| 项 | 当前处理 |
|---|---|
| DuckDB JDBC 离线来源 | 已解决：2.0.1.0，官方哈希和原生 JDBC 查询已验证；其他环境按相同坐标和哈希准备 |
| 超大数据量与保留期 | M9 不自动删除；后续单独确认保留策略 |
| 性能基线 | 500 ms 是本地初始目标，不是生产承诺；以实测结果调整 |
| M6 WSL 安装 | 保持待确认，不擅自安装 |
| .NET / Go 优先级 | 保持远期，不进入当前 M9 |

## 8. 变更记录

### 2026-12-09

- 设计文档升级到 v0.5：按用户提供的调用链参考界面，将 M9-4 链路详情明确为“顶部完整摘要 + 左侧 Call Tree + 右侧节点详情/瀑布工作区”，Call Map 使用真实 EXIT/ENTRY 关系；不展示无数据的代码栈/日志页签。本轮只更新设计与进度，未修改页面代码。
- 正式重启全部服务并用内置浏览器检查控制台：两条完整跨语言链各 8 个 span，正常/慢/异常及三语言指标均可查询；修复 `start-all.sh` 在 DuckDB 就绪前启动探针的问题。原 JSONL 哈希不变，原页面首次指标加载竞争留待 M9-4，详见 4.6。
- M9-1/M9-2 DuckDB 接入完成：固定并校验 JDBC 2.0.1.0，默认存储切换为 DuckDB，实现四类数据幂等入库、批量事务、独立查询、文件锁和重启恢复。离线构建、真实 HTTP、并发/冲突、真实 Node.js/Python → Java 探针及重启验证通过，详见 4.5；M9-3 至 M9-5 未实施。
- M9-1 存储边界代码完成：新增 `TelemetryStore`、DTO 和 `MemoryJsonlStore`，旧 `Store` 改为 JSON 适配层。离线构建、`SELFTEST PASS`、Node.js/Python 语法和独立端口真实 HTTP 回归通过；旧重复写入、重启不恢复及 JSONL 行为保持不变。DuckDB JDBC 仍缺失，M9-1 仅标为部分完成，详见 4.4。
- 设计文档升级到 v0.4：补充跨服务 traceId 聚合展示、JVM/Node.js/Python 指标布局与语义、进程数据状态、链路/指标双向联动及对应 API 和验收标准。本轮只修改设计、进度、README 和 AGENTS 约束，未改存储、API、探针或页面代码，未运行构建和浏览器验证。
- 完成 M3/M4 跨语言链路收尾、时间轴统一、重入 span 清理和 traceparent 父子关系修复，并通过端到端验证。
- 设计文档升级到 v0.3，新增第 11 节“DuckDB 存储与链路页面”。
- 新建本进度文档，记录 M9 设计完成、实现未开始的真实状态。
- 新增根目录 `AGENTS.md`，统一项目入口、离线构建、端到端验证、文档同步和 DuckDB 实施约束。
- 补强链路前端视觉设计：现代化控制台风格、完整设计令牌、列表与详情线框、响应式和可访问性；将桌面/移动端视觉检查纳入 M9-4 验收。
- 工作区已完整复制迁移到 `D:/code`，原 ZCode 工作区保留备份；复制后逐文件比对一致，新目录无旧路径硬编码。已在新目录通过离线构建、`SELFTEST PASS` 和完整真实请求回归（`ALL E2E CHECKS PASS AT D:/code`），服务改由 `D:/code/mini-apm` 启动。
