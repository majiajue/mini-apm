# mini-apm 进度文档

> 最近更新于 2026-12-13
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
- M5 已验证 Java 探针限额、故障恢复、批量上报和采样，业务 P99 仍需优化。M6 安装 WSL 编译工具和 JRE 前仍需单独确认。

## 2. 里程碑状态

| 里程碑 | 状态 | 已有证据 / 下一步 |
|---|---|---|
| M0 工程骨架 | 已完成 | 离线 Maven 构建与探针组装通过，收集端和四个演示服务可启动 |
| M1 注入与隔离 | 已完成 | `/agent/check` 返回 bridge 可见、ASM 和 agent-core 不可见 |
| M2 数据通路 | 已完成 | Java、Node.js、Python 进程注册和指标可查询，批量 gzip 上报已跑通 |
| M3 HTTP 入口 | 已完成 | 正常、慢请求、异常请求均有链路；错误状态和慢耗时已验证 |
| M4 JDBC、HTTP 出口、跨进程 | 已完成 | 两条跨语言链均为正确的 8 个 span；JDBC、HTTP 出口和跨服务父子关系已验证 |
| M5 采样、容错、开销 | 进行中 | [4.46](#446-内嵌链路写入与轻量状态查询) 已测单请求上限、10% 采样、小堆断连、错误预留和批量重试。P99 增幅未稳定低于 10% |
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

### 4.22 英文控制台与登录页

- 为 Java/Rust 共享的单页控制台及 Rust 登录页增加英语。覆盖七个一级导航、筛选、表格、链路日志和异常、告警操作、加载与失败提示、图表标签和辅助功能名称。语言选择支持浏览器保存和链接指定，切换时保留 URL 中的路由与过滤参数。
- Rust collector 离线 release 构建通过。Java 构建第一次因默认 Maven 缓存 `/opt/repository` 不可用失败，使用 `MAVEN_OPTS="-Dmaven.repo.local=$HOME/.m2/repository" bash scripts/build.sh` 通过，Java 探针 SelfTest 通过。
- 在独立双租户 HTTPS 实例使用 Chrome 1440×900 和 390×844 验证英语登录和无效令牌提示、七个导航、真实 OTLP 500 详情和关联日志、中英文切换、刷新后的语言选择、筛选与模拟 503 后的重试。两种视口均无整页横向溢出。另在 15 万条链路的独立数据库副本验证英文列表每页 50 条的下一页和返回上一页。截图在主工程 `logs/ui-language.rbSLZS/v4/`。7072 仍运行原构建。

### 4.23 主机、Kubernetes 与中间件监控

- 新增 `mini-apm/deploy/infra/` 的六个 OTel Contrib 采集配置、共用的 HTTPS 出口、Kubernetes DaemonSet、ServiceAccount 和 RBAC。共享控制台增加「基础设施 / Infrastructure」导航、目标搜索、类型过滤、分页与指标曲线。保留应用运行时指标入口。
- 使用官方校验和核对的 darwin/arm64 `otelcol-contrib 0.138.0` 运行六个 receiver，隔离的双租户 Rust 实例接收；为缩短验收等待将采集间隔从 30 秒调至 2 秒。实采本机 CPU、内存、文件系统；独立 Docker 容器实采 Redis 7、PostgreSQL 16、MySQL 8.4、NGINX。每类回读至少两个快照，另一租户查询为空。MySQL 首轮出现 performance_schema 表读权限错误，给隔离测试账号补齐 SELECT 后复测，六个采集进程均未记录采集错误。MySQL 本次确认了线程数和缓冲池用量，配置容量指标未在本次回执中确认。
- Kubernetes 用该版本上游 stats-summary.json 经本地 HTTP 回放，标准 kubeletstats receiver 写入节点与不同 UID 的 Pod，和中间件走同一条 HTTPS 上报路径。开发机没有 Kubernetes 当前上下文。DaemonSet 未部署；节点证书、ServiceAccount 鉴权和真实集群规模待验收。本地直接验证原版 Kubernetes 配置因缺少集群挂载的 CA 文件而终止。
- 执行 Rust 离线 release 构建及单测、Java 离线构建与 SelfTest；在 Chrome 1440px 英文和 390px 中文分别操作目标筛选、空结果及六类曲线。指标和截图回执位于主工程 `logs/infra.bICdiq/final/`。本轮未替换 7072。

### 4.24 从应用 Span 回看原 Pod 的指标

- Rust Collector 的 OTLP traces 接收器保留 Kubernetes 资源身份。链路详情新增中英文 Pod 指标入口，使用租户、Span 身份、Pod UID 及请求时间查询。含有效样本的历史实例可以在下线后被选中。接入说明、设计和 SkyWalking 对比表已同步。
- 在独立的单节点 k3s v1.33.6 集群中，对 `apm-check/orders` 发起真实的 HTTP 慢请求，随后用 `kubectl delete pod orders` 和 `kubectl create -f pod.json` 重建同名 Pod 并重复请求。Pod 内的 OTel Python SDK 生成 Span，验收程序通过租户 HTTPS 接口转发原始 OTLP protobuf。官方 kubeletstats 0.138.0 通过 API Server 代理每 2 秒读取真实 kubelet 统计。生产 DaemonSet 使用 ServiceAccount 直连节点 10250 的路径与多节点容量仍待单独验收。
- 两代请求分别为 854.505 ms、850.419 ms。重建后查询旧请求，只回读旧 UID 的 4 个快照；新请求只回读新 UID 的 2 个快照。第二租户直接访问两条链路及其 Pod 关联接口均为 404，按已知实例和窗口查询指标为空。将同一条应用 Span 单独写入第二租户后，关联返回 `no_samples`。
- Chrome 桌面英文 1440px 和移动中文 390px 从旧请求点击跳转，实例选择及 CPU、内存工作集曲线通过。原始 UID、Trace ID、时间窗口及截图在主工程 `logs/pod-history.TZUyKf/first/`。本轮使用独立测试 Collector，7072 保持原运行版本。
- 执行 `cargo fmt --check`、`cargo test --release --locked --offline`（7 项通过）、Java 离线构建和探针 SelfTest。新单测覆盖缺少 UID、旧样本在窗口外、同名不同 UID、多个候选实例及服务实例不符。首次测试数据的纳秒换算发生 INT32 溢出，改用 BIGINT 后复测通过。Rust release Clippy 检查通过。
- 在独立 19156 端口用四个真实演示服务回归。Node → Java → Java 和 Python → Java → Java 均为 8 个 Span，各含 3 个 JDBC、2 个 HTTP 出口。跨服务父子关系、起始时间、四服务指标、慢请求、真实 500 和探针类隔离通过。首轮脚本把 JDBC 出口计入 HTTP 出口，按 component 修正断言后以新数据库复测通过。

### 4.25 基础设施列表按需查询

- Rust Collector 使用现有租户读连接，在 `processes` 上按服务与实例做游标分页，默认 50 行、最多 100 行。每行只读取服务、实例和最近上报时间。沿用现有表结构与 DuckDB 驱动。控制台支持关键词防抖、类型筛选、翻页和错误重试，从列表打开单个实例的曲线也无需下载完整注册清单。Java 收集端兼容原响应。
- 在独立双租户 HTTPS 收集端生成 5,000 个 Kubernetes 实例和 5,000 个 Redis 实例，另有一个普通应用。分别验证 100 页共 10,000 个唯一目标、页大小上限、末页、非法游标、大小写及字面量搜索，以及未登录、上报角色和租户间的读取边界。通过标准 OTLP 上报所选 Redis 实例的指标并在浏览器中回读。
- 同一持久 HTTPS 连接交替请求原注册清单和新列表首屏，各预热一次，随后各采 30 次。旧接口响应体 1,475,134 字节，新接口首屏 4,128 字节。客户端 HTTP P95 分别为 27.80 ms 和 7.80 ms。这是本机内嵌 DuckDB、单客户端的读取结果。
- Chrome 桌面英文 1440px 与移动中文 390px 实际操作了下一页、上一页、类型筛选、无结果、503 后重试、指标详情和返回。首轮视觉检查发现窄屏按钮需要横滚，改为纵向实例信息并以长实例名复验，按钮完整可见，触控高度至少 44px。单页从登录到打开指标没有发起完整进程清单请求。在独立 Java Collector 写入 51 个实例，浏览器分页、搜索和原进程页通过。
- 执行 Rust `cargo build --release --locked --offline`、fmt、8 项单测与 Clippy；Java 离线构建及探针 SelfTest 均通过。测量与截图在主工程 `logs/infra-page.QO4QFl/final/`。此次未升级 7072。完整进程管理页和显式展开的指标实例选择器仍会加载原清单。

### 4.26 进程和指标选择器按需加载，查询短时排队

- Rust 新增租户内的服务名、进程列表、实例选择和详情四个查询视图。继续使用原表与读连接池。进程页按服务、实例和游标取 50 行，只在展开详情时读取选中实例的注册元数据。指标选择器支持搜索与前后翻页，保留历史实例与已提交查询的筛选条件。桌面和移动控制台共用一套分页逻辑。Java Collector 使用原接口并在浏览器分页。
- 独立 HTTPS 双租户、内嵌 DuckDB，写入 10,000 个测试基础设施实例和 1 个普通应用实例。读完 10,001 个目录键并核对有序、无重无漏，验证租户隔离、角色、缺失详情、字面量查询及真实 OTLP 指标回读。样例包含三个服务，服务名视图返回 56 字节；大量不同服务名的下拉列表容量仍需另测。
- 单客户端在同一 HTTPS 连接上顺序交替读取各接口，预热后各 30 次。原进程清单 1,735,176 字节、P95 20.25 ms；目录首屏 7,128 字节、2.71 ms；实例选择首屏 2,628 字节、1.55 ms；关键词唯一命中 131 字节、1.86 ms；展开一条详情 293 字节、2.74 ms。这里的测量为响应体字节和客户端 HTTP 耗时。
- 双租户均分默认 8 个查询配额，单租户 4 个活动配额、2 个读连接。在 16 客户端持续交替读取列表、实例、详情与搜索的短测中，原立即拒绝策略返回 66 个 HTTP 200 和 414 个 503。复用限额准入逻辑后，等待区容量为 16，最长等待 100 ms，复测 480/480 成功、P95 18.79 ms；4 并发为 120/120 成功、P95 3.75 ms。读连接数保持 2。状态接口记录 476 次进入等待，结束时排队及累计拒绝均为 0，另一租户等待次数为 0。这组数据限于本机短查询。
- Chrome 1440px 英文及 390px 中文实操搜索、翻页、选中不在首页的实例、展开详情、503 后重试、切换服务及历史实例。修正了展开选择器时的控件错位及同服务提交查询时清空搜索的问题；正常路径没有请求原全量清单。独立 Java Collector 以 51 个实例验证兼容路径。Rust 离线 release 构建、fmt、10 项单测与 Clippy 通过，Java 离线构建与 SelfTest 通过。原拒绝策略和新策略回执分别在主工程 `logs/process-page.xQnPcy/final/`、`logs/process-page.xQnPcy/candidate/`。本轮没有替换正在监听 7072 的服务。

### 4.27 Redis 实例告警、调用定位及可选 HTTPS 通知

- 设计及代码完成。Rust 的 `redis.rs` 复用同一套 SQL 计算命中率、命中、未命中和淘汰增量，`alerts.rs` 按实例触发和恢复并提供变化游标，`db.rs` 为 v2 增加可空的事件实例列。修改 `main.rs`、`otlp.rs`、单 HTML 和 `deploy/infra/redis.yaml`。告警可按实际触发窗口跳回实例，只在点击时查询显式标记目标的 Redis 客户端 Span。独立的 `scripts/forward-alerts.py` 用 SQLite 持久化投递进度，默认不开启。设计见第 12 节，配置见[部署指南](../mini-apm/deploy/infra/README.md#redis-alerts)。
- 构建通过。Rust 使用本机 DuckDB 2.0.1，运行 `cargo fmt --check`、`cargo build --release --locked --offline`、`cargo test --release --locked --offline`（12 项）、`cargo clippy --release --locked --offline --all-targets --no-deps -- -D warnings`。Java 使用 `MAVEN_OPTS="-Dmaven.repo.local=$HOME/.m2/repository" bash scripts/build.sh` 及 `java -cp "agent-core/target/agent-core.jar:bridge/target/bridge.jar:dist/agent/lib/asm-9.7.1.jar" mini.apm.agent.selftest.SelfTest`。在独立 19156 端口回归，真实 Node、Python 经两个 Java 服务的链路各 8 Span，父子关系、跨服务时间、隔离、4 个服务指标、慢请求和异常通过。
- 本机端到端通过。独立 Redis 7 容器，官方 Contrib 0.138.0 校验 30 秒配置，实测临时改为 2 秒。末轮 `INFO stats` 和查询均为 25 命中、75 未命中、25% 命中率、1,312 个淘汰键。首次评估触发 2 条，重复评估新增 0 条，确认后两条均恢复。初测受测试键被淘汰干扰，调整施压和写入顺序，改用首次采集值为基线。标准 Python SDK 记录真实 Redis 调用，重复上报后仅匹配 1 条；其他实例、时段及租户、未标记调用和 MySQL 对照均不匹配。只有带指定属性的客户端 Span 才可关联，未做自动识别。
- 本机 HTTPS Webhook 首次 503，重试的幂等键和内容相同，2 条触发和 2 条恢复投递成功，转发器重启后新增 0 条。另运行 `python3 scripts/check-redis-alerts.py --binary collector-rust/target/release/mini-apm-collector --output "$(mktemp -d)/redis-check"`，使用已有 OTLP Python 环境模拟 53 个实例，106 条告警跨页投递无遗漏。测试环境 Python 3.9 的 urllib3 提示 LibreSSL 兼容性警告，转发器实际使用标准库 HTTPS。未发送到外部接收方。
- 在 Chrome 1440px 英文和 390px 中文下验证列表筛选、5 页前后翻页、编辑表单、503 后重试、告警到原窗口、指标到具体 Span，以及自动刷新期间保留上次手动查询的调用范围。四类原始 JSONL 各复制首条到隔离目录执行两次 JsonlMigrator，首轮各导入 1、次轮各跳过 1，原文件和样本哈希均未改变。重启读取 v2 样本库计数一致，另从末轮数据库副本重启核对 2 条事件、实例及时间戳。回执在主工程 `logs/redis-alert.fl83IH/{final,pages-ui,migration,backup-final,regression-final}/`。临时 Redis 容器已停止。
- 7072 本机恢复。原 `logs/rotation-retest-0vlf9srf/soak-24h/` 的进程已退出，进度停在 22,537.55 秒，没有最终结果，无法认定轮换成功。确认端口空闲，校验本地 CA 与证书并离线备份两租户数据库。尝试临时 launchctl 启动返回 78，移除临时任务后改用本机会话后台进程，未安装开机服务。当前 release 快照监听回环 HTTPS 7072 和 OTLP 4318，未认证状态查询 401。分别向 18085 和 18086 发真实 500，API 和 Chrome 核对状态、堆栈、请求日志和应用 ERROR，同租户 Trace ID 和 Span ID 一致，跨租户链路 404、日志为空，审计记录匹配。回执在主工程 `logs/rotation-redis.71vkDh/pre-soak-500s.json`。
- 长测进行中。北京时间 2026-12-12 20:13:54 在独立 53122 端口使用相同二进制快照启动 `python3 scripts/benchmark-rotation-soak.py`，参数 `--seconds 86400 --rotate-after 43200 --rate-per-tenant 12 --sample-seconds 10`，绑定本机测试 CA，完成脚本会再次向 7072 对应的两个演示应用发送 500。前 191 秒累计上报 4,580 次、查询和写入均 HTTP 200，上报 P95 上界 38 ms，链路查询 P95 上界 17 ms，收集端 RSS 峰值 413.8 MiB，各租户写入队列峰值 2/256，无失败或拒绝。下一步检查 `logs/rotation-redis.71vkDh/soak-24h/result.json`、换证窗口和末次 500。短时数据不作为全天结果，正式证书和远程合规审计仍需在交付环境验证。

### 4.28 基础设施实例缺测告警和规则分页

- 设计与代码完成。Rust 的 `db.rs` 为 v2 的 `alert_rules` 增加可空实例列；`alerts.rs`、`main.rs` 支持 `infra_missing`、轻量角标、规则搜索与独立游标。缺测只检查明确选择的目标，依靠采样时间判断。按最长窗口限定指标扫描，所有目标共用一次聚合和合并更新。单 HTML 支持中英文、实例行快捷创建或编辑、缺测窗口回跳和手机规则卡片。操作说明和验证命令见[部署指南](../mini-apm/deploy/infra/README.md#missing-metrics)。
- 构建通过。Rust 执行 `cargo fmt --check`、`cargo build --release --locked --offline`、`cargo test --release --locked --offline`（14 项）、`cargo clippy --release --locked --offline --all-targets --no-deps -- -D warnings`。首次增加规则页大小参数时误用原来的事件 limit 函数，修正为独立解析并限制 1–100 后通过。Java 执行 `MAVEN_OPTS="-Dmaven.repo.local=$HOME/.m2/repository" bash scripts/build.sh` 和 4.27 的 SelfTest 通过。
- 本机端到端通过。在已有 OTLP Python 环境运行 `python3 scripts/check-missing-metrics.py --binary collector-rust/target/release/mini-apm-collector --contrib /tmp/mini-apm-infra.28yMwX/otelcol-contrib --output <新目录>`。真实主机采集间隔临时改为 2 秒。停报 1 分钟窗口，后台每 30 秒评估，末轮距最后样本 87.809 秒触发，确认后未重复，恢复采集后同事件于触发后 30.011 秒自动解除。检查规则写入权限、错误参数、角标、触发和恢复通知流、另一租户无记录。只有主机做了真实停报，其他目标复用同一逻辑。测试环境仍有 Python 3.9 的 LibreSSL 兼容性提示。
- Chrome 1440px 英文和 390px 中文实操 54 个模拟 Redis 目标，验证基础设施搜索、两类列表独立翻页、规则筛选、从实例打开非当前页已有规则、新增、确认、查看缺测时间窗、停用关闭和 503 重试。Java 原接口未显示 Rust 专用入口，两种宽度均成功新建普通 P95 规则。另运行 `scripts/check-redis-alerts.py` 回归 106 条告警和通知去重。用临时脚本复验四类 JSONL 首行样本各导入 1 条，再次各跳过 1 条，原件和样本 SHA-256 不变。重启读取缺测事件库与上一版 v2 Redis 库的独立副本，事件、实例和时间戳匹配。
- 独立双租户 HTTPS，内嵌 DuckDB，单租户 1,000 条模拟缺测规则加 3 条内置规则。逐页取回 1,003 个唯一规则 ID。单连接预热后每项 30 次，原角标请求 259,178 字节、P95 4.39 ms，`view=badge` 为 66 字节、0.45 ms。固定 25 条事件，原全量规则响应 268,442 字节、7.04 ms，规则首屏 25 条为 16,302 字节、2.06 ms。16 客户端交替读取角标、首屏与关键词查询，预热后 480/480 成功、P95 18.83 ms。重复手动评估 P95 91.54 ms，未新增重复事件。缺测压测没有同规模真实指标流，不能据此估算持续写入时的评估延迟。
- 回执在主工程 `logs/infra-missing.ifoDNP/` 下的 `live-final/result.json`、`bench/timings.json`、`ui-polished/`、`java-test/`、`redis-upgrade/` 和 `restored/`。本轮未替换运行中的 7072 与 53122。长测进程 16911 和 16925 在 20:29 仍在运行，尚未到轮换时间。上轮 Quack 扩展目录不存在，本轮仅验收内嵌存储。下一步在 Quack 校验批量合并更新并压测有负载的采集缺口，补充通知静默与路由。

### 4.29 维护期静默、Webhook 路由和投递历史

- 设计及代码完成。Rust `schema.sql` 和 `silences.rs` 在租户库中增加维护窗口和基于通知到期时间的游标，`main.rs`、`alerts.rs` 接入管理及查询 API。保留原始告警时间线和状态。共享单 HTML 在 Rust 告警中心增加中英文静默管理。独立的 `scripts/forward-alerts.py` 保留单地址模式，另支持每个租户最多 8 个独立接收地址，可按服务、实例、规则、指标、级别选择，增加 SQLite 尝试记录和只读历史查询。无新增运行依赖。配置见[告警分流与维护静默](../mini-apm/deploy/infra/README.md#alert-routing-and-silences)。
- 构建通过。DuckDB 2.0.1 本地环境执行 `cargo fmt --check`、`cargo build --release --locked --offline`、`cargo test --release --locked --offline`（16 项）、`cargo clippy --release --locked --offline --all-targets --no-deps -- -D warnings`。Java 执行 `MAVEN_OPTS="-Dmaven.repo.local=$HOME/.m2/repository" bash scripts/build.sh` 和 4.27 的 SelfTest 通过。`git diff --check` 通过。
- 本机双租户 HTTPS 端到端通过。在现有 OTLP Python 环境运行 `python3 scripts/check-alert-routing.py --binary collector-rust/target/release/mini-apm-collector --output <新目录>`。三条接收路径仅使用本机测试服务器。校验权限、错误参数、跨租户取消 404、审计、原因脱敏、提前取消及 1 分钟自然到期。原始流 8 条变化，静默期触发又关闭的 2 条保留在原始流。投递按配置筛选和分发后 6 次 HTTP 204，另有 4 次故意返回的 503。故障期间另一接收器先成功，恢复后同键补发。重启转发器无重复。投递历史和本机接收器记录一致，未携带查询凭据。原单地址 `scripts/check-redis-alerts.py` 的 106 条告警重试及分页回归通过。Python 环境仍有 urllib3 的 LibreSSL 提示。
- Chrome 英文 1440px 和中文 390px 实测创建、冲突提示、列表翻页、取消、历史筛选、模拟 503 后重试。Java 独立收集端未显示 Rust 专用入口，两种尺寸均可创建普通规则。8 个并发请求写同一服务静默，1 个成功、7 个 HTTP 409。临时 SQLite 预置 10,000 行，模拟成功写入下一条后记录仍为 10,000 行，历史单次上限 1,000 条。复制两份测试库分别重启两次，核对历史、计划中的 11 条窗口及通知流。另在隔离目录重复执行四类 JSONL 首行迁移，首轮各导入 1、次轮各跳过 1，原文件和样本哈希保持一致。
- 回执位于主工程 `logs/alert-routing.5A4GXC/{final,redis-final,chrome,java,limits,restored-initial,restored-chrome,migration}/`。本轮测试为嵌入式 DuckDB，未验证 Quack、外部值班平台或实际人员阅读。未替换 7072 或长测快照，旧版转发器不会执行静默策略，发布需同步升级。20:39 双租户长测进程仍存活，已运行 1,513 秒，累计 36,178 次上报，未发生写入失败或拒绝。轮换和最终回执仍待核对。后续补 Kafka 消费积压与告警升级策略。

### 4.30 Kafka 消费组积压、分区完整性与告警回跳

- 设计和代码完成。新增 [kafka.yaml](../mini-apm/deploy/infra/kafka.yaml)、Rust `kafka.rs` 和 `scripts/check-kafka-lag.py`。更新 `main.rs`、`queries.rs`、`db.rs`、`alerts.rs`、`silences.rs`、共享单 HTML、`scripts/forward-alerts.py` 和中英文说明。沿用 OTLP、v2 指标存储及现有写队列，应用探针不变。事件表增加可空消费组和主题列。按集群、消费组和主题独立触发及恢复，缺失、过期、负数和不完整采样保留状态。Webhook 可按消费组或主题路由。[部署及验证](../mini-apm/deploy/infra/README.md#kafka-consumer-lag)
- 构建通过。DuckDB 2.0.1，执行 `cargo fmt --check`、`cargo test --release --locked --offline`（17 项）、`cargo build --release --locked --offline`、`cargo clippy --release --locked --offline --all-targets --no-deps -- -D warnings`。Java 执行 `MAVEN_OPTS="-Dmaven.repo.local=$HOME/.m2/repository" bash scripts/build.sh` 和 4.27 的 SelfTest 通过。
- 本机端到端通过。执行 `docker pull apache/kafka:3.9.1` 和 `python3 scripts/check-kafka-lag.py --binary collector-rust/target/release/mini-apm-collector --contrib <otelcol-contrib> --output <新目录>`。Contrib 0.138.0 校验默认 30 秒配置，临时改为 2 秒实采。单节点 Kafka 的 orders 主题 2 个分区，真实写入和消费 100 条，命令行与查询的积压均从 100 到 0。阈值 50 只有一个事件，确认、重复评估、同事件恢复和两租户隔离通过。partial 组只提交分区 0，明细之一为 −1，界面显示 1/2 和采样不完整，未误报为零。按组和主题匹配验证了通知数据和本地路由判断。另执行 `scripts/check-alert-routing.py` 和 `scripts/check-redis-alerts.py`，多路静默与 106 条 Redis 告警回归通过。
- Chrome 英文 1440px 和中文 390px 用上述两组及另 26 个模拟组实测。模拟 OTLP 重发两次，列表仍为 28 组。验证筛选、25+3 翻页、缺测详情、图表数据表、切换窗口、503 重试、告警编辑控件及原时间窗回跳。初测故障注入与切换窗口请求重叠，改为等待对应请求后再注入。消费命令改为读取 100 条后正常退出。末轮中英文均通过。Java 两种屏宽普通规则兼容性通过。四类 JSONL 各复制首行后运行两次 JsonlMigrator，首轮各导入 1 条，重放各跳过 1 条，原文件和副本哈希未变。实采库副本重启两次，逐点核对曲线和通知时间线相同，中文桌面和英文手机均显示最新 0、峰值 100。
- 本机查询对照。用本地 DuckDB C API 在隔离库生成 1,000 组 × 4 分区 × 60 个采样时刻，间隔 30 秒，另加 60 条主题元数据。比较本轮 Kafka 初版逐行解析标签与先取不同标签、选择目标再关联明细的版本。相同二进制构建参数、同一库、回环 HTTP、无并发写入。串行各 12 次，列表和详情中位数分别从 28.58 / 27.81 ms 降至 10.93 / 10.08 ms。16 并发交替请求列表和单组详情，每轮各 160 条，按先后相反顺序再测一次。初版两轮分别有 76 和 72 次 HTTP 503，成功请求 P95 为 230.04–239.34 ms。优化后两轮各 320 条均返回正确数据，列表 P95 为 92.50 / 93.29 ms，详情 P95 为 91.87 / 92.97 ms，合计吞吐各约 183 次/秒。按约 50 ms 间隔采样收集端 RSS，峰值从 253.02 / 264.81 MiB 降至 216.64 / 219.25 MiB。短测结果不代表持续混合读写容量。
- 回执在主工程 `logs/kafka.aTUPRZ/{verify,final,restored,java-final,migration,volume,routes,redis}/`。有 Python urllib3 的 LibreSSL 环境提示。临时 Kafka 已停止，未替换 7072 或正在执行的长测快照。20:55 长测约 41 分钟，两个租户写入失败和拒绝均为 0，队列峰值各 3，收集端采样峰值 596.875 MiB。证书轮换及最终结果仍待实测。Kafka 未验证远程 TLS/SASL、多节点故障切换、Quack 或单个消费组消失告警。后续补单组缺测及未确认告警升级。

### 4.31 Kafka 消费组完整采样缺测

- 设计、代码及构建完成。更新 Rust `alerts.rs`、`kafka.rs`、`db.rs`，共享单 HTML 和 `scripts/check-kafka-lag.py`。v2 规则表增加可空消费组、主题列。新规则精确匹配集群、组与主题，复用趋势图的分区完整性判断，按每条规则窗口分别检查，批量合并事件状态。普通 Kafka 积压阈值及整体实例缺测仍独立工作。中英文详情可直接新增或找到已有规则。已同步设计、商用路线图、双语 README 和[部署说明](../mini-apm/deploy/infra/README.md#单个消费组缺测)。
- 使用本地 DuckDB 2.0.1 执行 `cargo test --release --locked --offline`（18 项）、`cargo build --release --locked --offline`、`cargo fmt --check`、`cargo clippy --release --locked --offline --all-targets --no-deps -- -D warnings`。Java 离线构建及 SelfTest 与 4.30 相同。单测验证包含边界、不同窗口、未来点、相似组名、分区不全、事件去重、规则改目标及搜索。均通过。
- 本机端到端通过。在 OTLP Python 环境执行 `python3 scripts/check-kafka-lag.py --group-watch --binary collector-rust/target/release/mini-apm-collector --contrib <otelcol-contrib> --output <新目录>`。独立 Docker Kafka 3.9.1、Contrib 0.138.0（实采 2 秒）、双租户 HTTPS 和内嵌 DuckDB。复核 100 条消息消费后积压回零。仅删除临时集群内 order-workers 组，partial 组同主题持续上报。1 分钟窗口，最后完整采样后 76.510 秒后台触发，集群规则未触发。确认后仅重建分区 0 的位点，保持已确认。补齐两个分区后自动恢复。可投递变化流同事件触发与恢复各一次，另一租户无事件。此轮未发外部通知。
- Chrome 1440px 英文及 390px 中文操作模拟双主题和重复 OTLP 上报。验证从详情新建、分页、搜索、筛选、确认、回跳、503 重试、重开同一规则和停用关闭，原集群规则仍启用。Java 双屏普通规则回归通过。四类 JSONL 首行副本两次迁移，首轮各导入 1，次轮各跳过 1，原件和样本哈希不变。4.30 与本轮实采数据库副本分别重启两次，原有变化流和规则保留，分别 4 和 6 条规则。
- 本地隔离库 24 万条分区样本，1,000 个有效消费组和 100 个缺测组，合计 1,100 条 60 分钟规则。回环 HTTP 串行调用 20 次 `POST /api/alerts/evaluate`，首次精确触发 100 个缺测组，后续新增 0，整批中位耗时 75.53 ms，P95 为 85.99 ms。仅为本机无并发写入的短测。
- `scripts/check-missing-metrics.py` 实际停止并重启主机接收器，88.617 秒触发，确认、恢复与租户隔离通过。回执在主工程 `logs/kafka-watch.ah6kU2/{real,ui,host,volume,restored-real,restored-final,migration,java}/`。Python urllib3 有 LibreSSL 提示，Kafka 测试容器启动时客户端短暂重试后成功。未验证多节点 Kafka、Quack、消费者处理进度停滞或客户 Webhook。未替换 7072 和双租户长测，21:03 原长测仍在运行，证书轮换待验收。后续补未确认告警自动升级。

### 4.32 未确认告警自动升级

- 设计及代码完成。Rust `main.rs` 与 `silences.rs` 增加只读升级候选及按 ID 复查，沿用租户鉴权、审计、静默。转发器 `scripts/forward-alerts.py` 支持按接收器配置 `escalateAfterMinutes`，在每次升级请求及重试前复查状态。成功后在 SQLite 记录仍需跟踪的事件，按接收器独立补发恢复和关闭。未调整 DuckDB 表、原始变化流、告警状态或应用探针。新增 `scripts/check-alert-escalation.py`，同步设计、路线图、双语 README 及[配置示例](../mini-apm/deploy/infra/README.md#escalation-for-unacknowledged-alerts)。
- 构建通过。DuckDB 2.0.1 执行 `cargo test --release --locked --offline`（19 项）、`cargo build --release --locked --offline`、`cargo fmt --check`、`cargo clippy --release --locked --offline --all-targets --no-deps -- -D warnings`、`git diff --check`。单测验证触发时静默、截止时间处静默、超时边界、确认、分页、原始变化流不变及终态。
- 本机双租户 HTTPS 实测通过。在已有 OTLP Python 环境执行 `python3 scripts/check-alert-escalation.py --binary collector-rust/target/release/mini-apm-collector --output <新目录>`。首级、1 分钟升级、3 分钟升级三个本机接收器。连续模式首次升级在触发后 60.373 秒发出。HTTP 503 后同键重试成功，另一个接收器请求在返回 503 前确认事件，未再投递。静默解除后补发仍未确认的超时事件，升级后恢复或关闭只通知已有成功回执的升级路径。共 20 次 HTTPS 请求，首级 12 次成功，二级 6 次成功、故意返回 503 两次，三级未提前触发。未等待 3 分钟实发。查询权限、错误配置、租户隔离及 `--history 20` 对账通过。部署示例替换为本机地址后校验出两条普通路径及 5、15 分钟两级配置。
- 额外回归。隔离库通过 DuckDB C API 构造 105 条超时事件，分两页升级，重启转发器后新增 0，收集端重启后模拟全部恢复，发送 105 条恢复，再次重启新增 0。210 个幂等键各不相同，待跟踪回执归零。在前一版转发器 SQLite 副本上重复，旧的 10 条尝试、3 条进度和 6 条普通通知回执均保留，原文件哈希不变。`scripts/check-alert-routing.py`、`scripts/check-redis-alerts.py` 原有静默、故障分流、重试及 106 条告警回归通过。
- 回执位于主工程 `logs/escalations.Yhxo7b/{real,bulk,upgrade,routing,redis}/`。urllib3 提示当前 Python 使用 LibreSSL。未联系外部值班平台，不能证明人员阅读。最终状态检查后已发出的请求无法撤回，接收器仍需按幂等键去重。未替换 7072 或 24 小时长测快照。21:11 长测运行约 57 分钟，两个租户写入失败和拒绝均为 0，队列峰值各 3，收集端采样 RSS 峰值 597.14 MiB，轮换和最终验收未完成。后续补主机磁盘 I/O 与网卡吞吐指标、轮值计划。

### 4.33 主机磁盘 I/O 与网卡监控

- 设计和代码完成。新增 Rust `host_io.rs`、`scripts/check-host-io.py`。更新 `deploy/infra/host.yaml`、Rust `main.rs`、`queries.rs`、`db.rs`、`alerts.rs`、`silences.rs`、`scripts/forward-alerts.py` 和共享单 HTML。应用探针、默认存储、原始查询协议不变。主机概览按需取数。磁盘与网卡可按设备搜索、分页、查曲线、配置峰值告警并回看触发窗口。[中英文使用与部署](../mini-apm/deploy/infra/README.md#host-io)
- 构建通过。使用本机 DuckDB 2.0.1 动态库，执行 `cargo test --release --locked --offline`（20 项通过）、`cargo build --release --locked --offline`、`cargo fmt --check` 和 `cargo clippy --release --locked --offline --all-targets --no-deps -- -D warnings`。主工程离线 `bash scripts/build.sh` 和 `mini.apm.agent.selftest.SelfTest` 通过。未增加依赖。
- 本机实采。Contrib 0.138.0 校验 host 配置并运行。执行 `scripts/check-host-io.py --binary collector-rust/target/release/mini-apm-collector --contrib /tmp/mini-apm-infra.28yMwX/otelcol-contrib --output <独立目录>`。双租户 HTTPS，2 秒采样，32 MiB 临时文件写入并同步。使用原始 OTLP 纳秒时间与计数差独立复算两块磁盘的吞吐、IOPS、平均耗时和 lo0 的收发、错误与丢包速率。首轮 1 MiB/s 测试阈值被其他回环流量持续超过，恢复等待超时。改为 128 MiB TCP 回环流量、测试阈值 24 MiB/s，第二轮收发峰值均为 72.06 MiB/s。查询优化后再跑一轮完整实采通过。触发、确认、重复评估、自动恢复、通知变化、非法参数、权限和租户隔离通过。测试阈值不影响产品默认值。现有 `check-redis-alerts.py` 和 `check-alert-escalation.py` 回归通过。测试环境有 urllib3 的 LibreSSL 警告。
- 存储和界面回归通过。对新库和旧 v2 Kafka 测试库副本各启动两次。新库曲线与事件逐项相同，旧库保留 6 条规则、2 个事件和 4 条变化。4 类 JSONL 各抽 1 行用 JsonlMigrator 首次导入、重复跳过，原件与样本哈希不变。Chrome 1440 英文、390 中文检查主机概览、55 个设备（含 28 个模拟接口）的分页和字面筛选、空结果、图例、数据表、503 后重试、规则保存和事件回跳。Java 页面普通规则操作通过。
- 查询优化。实采同一数据集的原始响应 4,914,047 字节，主机概览 1,618,036 字节，未压缩缩减 67.07%。以本地 DuckDB C API 构造单租户 28 个网卡 × 3,001 时刻 × 2 方向 × 3 指标，共 504,168 行，间隔 30 秒。独立 HTTP 端口 4 客户端共 48 次请求（16 次目录、32 次详情）。核对每次详情保留最新 3,000 点并标记截断，抽查首点时间与末点速率。按标签预聚合目录、先筛设备再分组后，128 MB、1 线程、1 读连接的 P95 由 1,307 ms 降至 622 ms。以下为短测，RSS 每 150 ms 采样，仅含收集端进程，未测并行写入和长期稳定性。

| DuckDB 预算 MB / 线程 / 读连接 | 查询 P95 | RSS 采样峰值 | 完成请求 |
| --- | ---: | ---: | ---: |
| 128 / 1 / 1 | 622 ms | 192.1 MiB | 48/48 |
| 192 / 2 / 1 | 358 ms | 242.5 MiB | 48/48 |
| 256 / 2 / 2 | 345 ms | 339.7 MiB | 48/48 |
| 384 / 4 / 2 | 253 ms | 464.6 MiB | 48/48 |
| 单租户引擎默认 / 默认 / 2 | 264 ms | 725.1 MiB | 48/48 |

- 192/2/2、192/4/1、256/4/2 仍出现 HTTP 503。用 192 MB、4 线程直接执行优化前 SQL 复现 DuckDB 内存分配失败。保留原运行默认值，部署说明补单租户小机器参数。回执位于主工程 `logs/host-io.nf48B8/{burst,final,volume,ui-final,migration,redis-alerts,alert-escalation}/`。未替换 7072 和长测快照。21:28 本地 CA 长测已运行约 74 分钟，双租户写入失败和拒绝均为 0，队列峰值各 3，收集端采样 RSS 峰值 597.14 MiB，尚未轮换。下一步验证 Linux 设备、混合写入下的内存余量及轮值表。

### 4.34 主机设备低内存查询与混合读写

- 设计与实现完成。4.33 同一份 504,168 行网卡数据副本复现 192/2/2、192/4/1、256/4/2 的 503。DuckDB 分段 profiling 显示，4 线程下仅筛选 18,006 行时原查询缓冲区峰值约 223 MiB。Rust `host_io.rs` 对设备名做字面量预筛，保留带转义的 JSON，再按设备和方向精确匹配。标签、元数据分阶段多字段提取。详情和告警共享换算规则。未调整数据库、应用探针、界面、运行默认预算和准入阈值。
- 构建通过。执行 `cargo test --release --locked --offline`（21 项通过，新增带引号、反斜杠、Unicode 转义及相似设备名的查询和告警测试）、`cargo build --release --locked --offline`、`cargo fmt --check` 和 `cargo clippy --release --locked --offline --all-targets --no-deps -- -D warnings`。现有 `scripts/check-otlp.py` 仅扩展测试夹具可选预算参数，使用默认参数单独跑过 HTTPS OTLP 验证。
- 原夹具单租户 4 并发、48 次只读 HTTP 请求，三组曾失败配置现在各通过 48 次，P95 依次为 110.58、85.91、67.02 ms，RSS 采样峰值依次为 218.78、224.13、275.20 MiB。128 MB、1 线程、1 读连接时 P95 由 622.22 降至 178.61 ms，RSS 采样峰值由 192.08 降至 114.91 MiB。未修改默认参数。新旧二进制分别查询同一批 OTLP 数据库副本，64 组目录、分页、筛选、空设备及详情的规范化 JSON 哈希一致。
- 新增 [benchmark-host-io.py](../mini-apm/scripts/benchmark-host-io.py)，在本机 OTLP Python 环境按[复现方法](production-ingest.md#主机设备并发读写)分别执行 `--kind network --clients 4 --requests 480`、`--kind disk --clients 4 --requests 480` 和 `--kind network --clients 16 --requests 2400`。每轮独立双租户 HTTPS、内嵌 DuckDB，每租户 192 MB、2 线程、2 读连接。单租户读写，另一租户检查目录隔离。预置 504,168 点，每个响应核对哈希。三轮写队列峰值均为 1 批，最终字节数和深度归零，无失败、拒绝或回滚。16 客户端一轮实际入库 9,632 个 Span、9,632 条应用错误及 514,402 点指标（含预置）。RSS 为整个收集端进程的混合读写阶段采样峰值。

| 类型 / 客户端 | 查询次数 | 查询 P95 | 查询每秒 | 上报请求 | 上报 P95 | RSS MiB |
| --- | ---: | ---: | ---: | ---: | ---: | ---: |
| 网卡 / 4 | 480 | 113.44 ms | 59.42 | 384 | 25.87 ms | 364.03 |
| 磁盘 / 4 | 480 | 114.74 ms | 57.74 | 348 | 33.60 ms | 355.52 |
| 网卡 / 16 | 2,400 | 351.75 ms | 59.30 | 1,806 | 26.82 ms | 423.23 |

- 本机真实 Contrib 验证 `scripts/check-host-io.py` 的第一轮与 16 客户端压测重叠，21:34:48 至 21:35:26 实测 lo0 仍超过 24 MiB/s，故自动恢复等待超时。保持 24 MiB/s 阈值，错开压测后复测，收包峰值 68.12 MiB/s，计数器复算、告警触发、确认、自动恢复与租户隔离均通过。OTLP Python 环境有 urllib3 的 LibreSSL 警告。
- 回执在主工程 `logs/iomem.KtrsQz/{volume,network,disk,network16,otlp,real,quiet}/` 和 `compare.json`。本轮为本机短测，最长混合读写 40.48 秒。未验证 Quack 远端和 Linux 的同等负载。未替换 7072 或长测快照。21:37 本地 CA 长测进程仍运行，约 83 分钟，两租户写入失败与拒绝均为 0，队列峰值各 3，采样 RSS 峰值 597.14 MiB。尚未轮换证书。后续补设备与进程的关联、轮值计划。

### 4.35 告警轮值与跨班恢复

- 设计和代码完成。新增 `scripts/_on_call.py`、`scripts/check-alert-rotation.py`，修改 `scripts/forward-alerts.py`。更新中英文 README、设计与商业路线图。独立转发器支持每周轮班、跨周、时区、临时替班和离线预览。普通通知、升级通知各自按最早可投递时间选人，恢复和关闭发给原接收成员。成员归属与成功回执在本地 SQLite 同一事务持久化。旧固定地址模式保留。无需更新 Java、Rust、应用探针或 DuckDB。[配置和复现](../mini-apm/deploy/infra/README.md#on-call-rotations)
- 构建与自测。主工程执行 `python3 -m py_compile scripts/_on_call.py scripts/forward-alerts.py scripts/check-alert-rotation.py` 通过。使用已有 OTLP Python 3.9 环境和本地 Rust release 二进制，分别运行 `python3 scripts/check-alert-rotation.py`、`python3 scripts/check-alert-routing.py`、`python3 scripts/check-alert-escalation.py`，均附 `--binary collector-rust/target/release/mini-apm-collector --output <新的本机目录>`。三项 HTTPS 回归通过，urllib3 仍提示本机 Python 使用 LibreSSL。
- 双租户、四个本机 HTTPS 路径。检查上海周一跨周边界、纽约冬夏偏移、临时替班起止、无效时间、重叠、重复成员和未知成员。旧班故障两次返回 400，新班仍收到新事件。修复后沿用原幂等键补发。静默取消后按解除时刻选择新班，未确认满一分钟后通知二线。移除原接收成员时两条路径都阻止误投并保留回执，恢复配置后主值和二线各收到一次真实 OTLP 指标恢复通知。共 12 次尝试、10 次成功，历史与请求一致，其他租户无记录。状态库无明文 Webhook URL，交班后归属与升级回执均清空。
- 从 4.32 测试 SQLite 拷贝升级，旧 20 条历史、进度与投递回执仍在，原文件 SHA-256 不变。使用文档所列配置在 12:30 与 13:00 离线预览，分别命中替班和原班。跨页实发 105 条触发和 105 条关闭，对应成员一致，210 个独立幂等键。两次重放投递均为 0。回执在主工程 `logs/on-call.rjjtNh/{real,routing,escalate,upgrade}/`。
- 仅验证回环服务。外部平台实际收件、人员确认和控制台排班编辑待做。未替换 7072 和本地 CA 长测快照。21:44 长测运行约 90 分钟，双租户写入失败与拒绝均为 0，队列峰值各 3，收集端 RSS 采样峰值 597.14 MiB，尚未执行中途证书轮换。后续继续进程关联和数据库慢查询。

### 4.36 Linux 主机进程与应用实例关联

- 设计与代码完成。三种探针的 `ProcessInfo.java`、`mininode.js`、`mini_python/__init__.py` 新增可选注册摘要。独立 `scripts/collect-linux-processes.py` 仅采指定进程，复用 OTLP 通道。Rust `main.rs` 和 `host_process.rs` 做租户内双向查询，单页 `index.html` 支持中英文目录、四项曲线、实例指标与链路跳转。未改存储结构、链路增强或默认部署。同步中英文 README、设计、路线图和[接入说明](../mini-apm/deploy/infra/README.md#linux-process-metrics)。
- 构建和自测通过。主工程执行 `MAVEN_OPTS="-Dmaven.repo.local=$HOME/.m2/repository" bash scripts/build.sh`、`java -cp "agent-core/target/agent-core.jar:bridge/target/bridge.jar:dist/agent/lib/asm-9.7.1.jar" mini.apm.agent.selftest.SelfTest`、`node --check node-agent/mininode.js`、`python3 -m py_compile scripts/{benchmark-tenants,check-otlp,check-host-process,collect-linux-processes}.py python-agent/mini_python/__init__.py`。在 `collector-rust` 使用本机 DuckDB 2.0.1 和对应 rpath 执行 `cargo test --release --locked --offline`（22 通过，含 PID 复用、错误 PID 和重复注册）、`cargo build --release --locked --offline`、`cargo fmt --check` 和 `cargo clippy --release --locked --offline --all-targets --no-deps -- -D warnings`。
- 实测通过。主工程 OTLP Python 环境执行 `python scripts/check-host-process.py --binary collector-rust/target/release/mini-apm-collector --output <新目录>`。初次 Docker 内域名解析到代理地址，TLS 握手失败。改用 host-gateway，测试脚本 `benchmark-tenants.py`、`check-otlp.py` 仅在显式开启时为临时证书增加 Docker 域名，保留校验。三个独立 Linux 应用容器均为 PID 1，各用一个共享对应 PID 命名空间的采样器。Java、Node、Python 分别收到 4、5、6 个采样时间点，首点 CPU 为空，其后 CPU、RSS、线程与文件描述符均有值。实测目录分页、字面搜索、双向关联、错误 ID 400、上报令牌查询 403 和租户 B 无数据。另用 `docker run --rm --network none --pull=never -i --user 65534:65534` 运行 Python 3.12 临时检查，验证同用户子进程退出、切换 PID 文件、模拟基线过期、无效文件和 FIFO 跳过，以及上报不含命令行和原始标识。
- 默认回归 `python scripts/check-otlp.py --binary collector-rust/target/release/mini-apm-collector --output <新目录> --otlp-port <空闲端口>` 通过。真实 GET /orders/42 返回 500，对应请求日志、RuntimeError 和应用 ERROR 与链路匹配。测试环境 urllib3 仍提示 LibreSSL。此项使用独立 OTLP 示例，未重跑多语言八段链路。
- Chrome 用实测库副本、27 个补充分页样本和一个旧版注册检查中英文 1440、1280、390 px 页面。初测跳转时浏览器测试 URL 匹配表达式不正确，改为核查目标路径和查询参数后通过。验证筛选、25+5 翻页、空状态、曲线、过期断点、图例、数据表、503 重试、链路时间窗和反向跳转。Java Collector 的共享页面兼容检查通过。实测回执与截图在主工程 `logs/host-process.hPn70q/{final,ui3,otlp}/`。
- 只验证本机 Linux 容器，尚未验证不同生产权限和跨主机部署。主机停报依据实例下的全部指标，不能分辨单个采集器中断。没有替换 7072 或长测二进制。22:01 本地 CA 双租户长测约 107 分钟，两个队列当前均为 0、峰值各 3，写入失败、拒绝和回滚均为 0，收集端采样 RSS 峰值 597.14 MiB。证书轮换尚未发生。后续补数据库慢查询关联与采集源停报诊断。

### 4.37 慢 SQL 指纹、P95 与 Span 定位

- 设计和代码完成。更新 Java `Tracer.java`，移除驱动调试字符串和连接 URL，按驱动尝试读取模板。新增 Rust `slow_sql.rs` 与 `scripts/check-slow-sql.py`，修改 `main.rs`、`ingest.rs`、`otlp.rs`、`analytics.rs`、`queries.rs`。按引擎与规范化语句生成指纹，聚合慢查询、纠正拓扑的固定 H2 名称并提供按耗时和错误过滤的明细。新旧协议共用流式队列体积计数。共享 `index.html` 增加中英文排名、明细翻页与 Span 跳转，旧 Java Collector 保留原表格。未新增依赖或数据库字段。已同步中英文 README、设计、商业路线图和[部署说明](production-ingest.md#慢-sql-与链路定位)。
- 主工程 `MAVEN_OPTS="-Dmaven.repo.local=$HOME/.m2/repository" bash scripts/build.sh`、`java -cp "agent-core/target/agent-core.jar:bridge/target/bridge.jar:dist/agent/lib/asm-9.7.1.jar" mini.apm.agent.selftest.SelfTest`、`python3 -m py_compile scripts/check-slow-sql.py` 通过。在 `collector-rust` 使用本机 DuckDB 2.0.1，执行 `cargo test --release --locked --offline`（24 项通过，含旧 JDBC 读时隐藏与原文未改）、`cargo build --release --locked --offline`、`cargo fmt --check`、`cargo clippy --release --locked --offline --all-targets --no-deps -- -D warnings` 通过。
- 双租户 HTTPS 执行 `python scripts/check-slow-sql.py --binary collector-rust/target/release/mini-apm-collector --output <新目录>`。真实 SQLite 延迟函数由 Python OpenTelemetry SDK 以新旧数据库字段上报，2 次归同组，最大 126.60 ms。模拟 PostgreSQL JDBC 31 个 Span，重放后仍为 31 次，错误 2 次，P95 300 ms，按相同耗时稳定翻页，详情、服务、窗口、角色 403、无效筛选 400、租户隔离及 Redis 排除均通过。响应无测试敏感标记。另开 1 MiB 队列发送 635,121 字节、5,000 个短 JDBC Span，规范化后超限返回 413，确认无部分写入，随后 2 个 Span 正常写入。
- 临时回环实例，使用组装探针副本和实际演示服务 8081–8084，未调用停止已有进程的脚本。实际请求 `/api/node`（`2b0b8e0e619f656c4d06164d94051544`）和 `/api/py`（`bc5b0d7c433d4ac89569a39df4e46ed1`）各 8 Span，验证 HTTP 出口父子关系、时间顺序、H2 的 3 个 JDBC 子节点和指纹。M1 隔离、四种服务的注册与指标、慢请求、真实 500 及异常栈通过。中间一次在错误片段到达前读取，重开测试库副本确认 500 已入库，临时脚本改为显式等待错误与慢请求后通过。另跑 `scripts/check-otlp.py`，真实 500 的请求日志、RuntimeError、应用 ERROR 与 Trace/Span ID 一致。测试环境 urllib3 仍提示 LibreSSL。
- Chrome 检查 1440、1280 和 390 px 中英文页面。初测连续打开时短暂显示前一条链路，已清空加载中的旧详情。复测 25+6 条翻页、阈值与错误过滤、空态、调用和链路两处 503 重试、精确 Span、返回保留筛选及服务切换通过。临时脚本曾与 Python 标准库 queue 同名，改名后最终版重测通过。Java Collector 另用临时 JDBC 记录验证中英文移动和桌面表格、链路、告警兼容。
- 本机短时只读压测。临时库额外插入 30 万条合成 JDBC Span，1 万个指纹，DuckDB 128 MiB、2 线程、1 个读连接，8 个 HTTP 客户端并发发出 12 次总览和 36 次明细查询。标签预筛前 P95 279.86 ms，RSS 采样峰值 112.27 MiB。预筛后两轮 P95 183.41 / 188.45 ms，RSS 峰值 116.72 / 118.86 MiB，均为零失败。主机缓存和运行负载会影响结果，未覆盖并发写入或远端存储。回执与截图在主工程 `logs/sql.xDKYKP/{accept,chain3,ui5,java,otlp2,volume,volume2,volume3}/`。
- 未替换 7072 或原长测快照。22:15 本地 CA 长测运行约 122 分钟，队列峰值各 3，写入失败、拒绝与回滚均为 0，采样 RSS 峰值 597.14 MiB，尚未轮换。真实 MySQL、PostgreSQL 驱动模板读取和执行计划待验证。下一步补采集源独立停报诊断及数据库实例指标关联。

### 4.38 主机与进程采集源独立停报

- 设计和代码完成。新增 Rust `host_sources.rs`、`scripts/check-host-sources.py`，更新 `alerts.rs`、`main.rs`、共享 `index.html` 和中英文 README、设计、商业路线图。主机和进程采集分别按 `infra_host_missing`、`infra_process_missing` 判断。保留实例整体规则，同一次评估扫描三个窗口类型，未配置来源规则时不解析来源元数据。采集状态与告警使用同一分类条件。新页面提供时段覆盖、最近样本、分时明细、告警新建与原规则编辑，点击事件回到触发窗口。未新增依赖、采集进程或数据库字段。[接入与范围](../mini-apm/deploy/infra/README.md#host-data-sources)
- 主工程执行 `MAVEN_OPTS="-Dmaven.repo.local=$HOME/.m2/repository" bash scripts/build.sh`、`java -cp "agent-core/target/agent-core.jar:bridge/target/bridge.jar:dist/agent/lib/asm-9.7.1.jar" mini.apm.agent.selftest.SelfTest`、`python3 -m py_compile scripts/check-host-sources.py` 通过。Rust 使用本机 DuckDB 2.0.1 与对应 rpath，`cargo test --release --locked --offline`（25 项，含不同窗口、边界、无效来源、未来点、禁用与切换）、`cargo build --release --locked --offline`、`cargo fmt --check`、`cargo clippy --release --locked --offline --all-targets --no-deps -- -D warnings` 通过。首次 Clippy 报测试语句包含无效的同文替换，已移除。
- 主工程 OTLP Python 环境运行 `scripts/check-host-sources.py` 两轮和 `scripts/check-missing-metrics.py` 一轮，均用 `--binary <本机 release 副本> --contrib /tmp/mini-apm-infra.28yMwX/otelcol-contrib --output <新目录>`。临时双租户 HTTPS 收集端，Contrib 0.138.0 采本机，Linux Docker 采样器观察容器自身 PID 1。共用同一个实例名，两个来源每 2 秒采集，规则窗口 1 分钟。主机单独停报两次分别在 87.682 和 86.327 秒后触发，进程单独停报两次分别在 89.557 和 89.861 秒后触发。第二轮主机断报窗口仍有进程 RSS 29 点，反向窗口有主机 7,770 点。确认不重复触发、后台恢复、事件变更、整机不误报、跨租户无数据、无效规则 400 和权限 403 均通过。原整机规则单独停报 86.762 秒触发并恢复。测试环境仍提示 urllib3 与 LibreSSL 兼容警告。
- 本机回环 HTTPS 复用 `check-alert-routing.py` 测试逻辑，临时将两类主机来源接到 ops 路由，验证真实接收、维护静默、503 重试、到期释放、重放与审计，未投递外部系统。Chrome 在真实回执库副本补入 28 条分页规则，检查 1440、1280、390 px 中英文查询、分时明细与刷新、503 重试、跨页编辑匹配、事件时间窗、规则筛选与新增，Java 版共享页面兼容检查通过。初测 URL 通配符未匹配实际地址，且补入的未来时间规则挤走新增规则，改用参数匹配及名称查询复测通过。回执和截图在主工程 `logs/sources.ubTAEn/{live,final,existing,routes,ui4,jfinal}/`。
- 此处监测同一实例中的来源类型，同来源多副本或多个 PID 仍共用状态。未在客户机群或 Quack 验证，也未替换 7072 和长测快照。22:26 本地 CA 双租户长测进程仍运行，约 133 分钟，队列当前均为 0、各自峰值 3，失败、拒绝、回滚均为 0，RSS 采样峰值 597.14 MiB，未到证书轮换时间。后续继续数据库实例指标与慢 SQL 关联，实测 PostgreSQL、MySQL 探针模板读取。

### 4.39 慢 SQL 调用与数据库实例指标

- 设计、代码与本机验证完成。Java `AgentConfig.java` 和 `Tracer.java` 增加可选 JDBC 地址到实例别名的映射，并补充 Connector/J 预编译模板读取。Rust `slow_sql.rs`、`otlp.rs` 支持受限的 `mini_apm.db.instance`；`index.html` 的调用列表和详情复用原指标页，按该次调用打开前后各 5 分钟。未改表结构或增加运行依赖。同步中英文 README、主工程和部署文档、设计、接入与商业路线图。
- 主工程 `MAVEN_OPTS="-Dmaven.repo.local=$HOME/.m2/repository" bash scripts/build.sh`、`java -cp "agent-core/target/agent-core.jar:bridge/target/bridge.jar:dist/agent/lib/asm-9.7.1.jar" mini.apm.agent.selftest.SelfTest` 通过。Rust 使用本地 DuckDB 2.0.1 动态库，执行 `cargo fmt --check`、`cargo clippy --release --locked --offline --all-targets --no-deps -- -D warnings`、`cargo test --release --locked --offline`（26 项）和 `cargo build --release --locked --offline` 通过。
- 新增 `scripts/fixtures/DatabaseClient.java` 和 `scripts/check-database-links.py`。在本地 OTLP Python 环境执行 `python scripts/check-database-links.py --binary collector-rust/target/release/mini-apm-collector --contrib <本机 otelcol-contrib> --pg-jar <42.7.13> --mysql-jar <9.6.0> --output <新目录>`。真实 Spring HTTP 请求、PostgreSQL 16、MySQL 8.4、Contrib 0.138.0、双租户 HTTPS。5 条请求对应 39 个 JDBC Span、4 个指纹，同一 PostgreSQL 模板 32 次，订单库与归档库独立映射，未配置与映射冲突均无目标。逐条核对父子关系、匿名化结果和租户隔离。最终结果在本地 `logs/sql-link.9rr7rm/db3/result.json`，已停止临时容器及进程。
- 首轮临时 PostgreSQL 未启用 TLS，等待指标超时。只在回环测试副本关闭数据库端 TLS。第二轮首个采样只有库大小，延长采样后确认第二个采样起有连接数。最终脚本要求各目标至少 4 个时间点，验证 PostgreSQL 连接数、库大小与 MySQL 线程、缓冲池用量和上限。部署模板保持不变。
- 运行 `python scripts/check-slow-sql.py --binary <release> --output <新目录>`，含真实 SQLite、模拟 JDBC 重放、OTLP 显式别名及非法值、P95、过滤与租户测试。临时脚本 `python3 <临时目录>/chain.py chain accept` 在演示端口空闲后验证 Node 和 Python 经两层 Java 各 8 Span、父子归属、隔离、指标、慢请求与 500。首轮 `scripts/check-otlp.py` 在 415 后复用连接出现 BrokenPipe；将后续畸形协议用例改用新连接，原状态断言保留。两次复验通过，末次真实 500 的 Trace ID `f9692f968a0e86102124a3c1d3cbfd18`、Span ID `f164bd46a8fd9cb4`，状态码、RuntimeError 堆栈、请求日志、脱敏 ERROR 均匹配。
- Chrome 桌面 1440/1280 和手机 390 px 中英文实测调用分页、阈值和错误过滤、同指纹不同目标、详情跳转、指标曲线、空目标、503 重试与后退。首轮移动端长标签与指纹重叠，改短标签并允许换行，复测通过。Java Collector 共用页面另测桌面与手机告警操作通过。
- `python3 <临时目录>/measure.py bench chain` 及两次新副本复测。临时库增加 30 万条含实例别名的模拟 JDBC Span、1 万指纹、31 个目标。DuckDB 128 MiB、2 线程、1 个查询连接、8 并发，每轮 12 次总览和 36 次调用明细，核对每页目标。3 轮共 144 次零错误，P95 分别为 202.64、203.80、203.73 ms，Collector RSS 采样峰值 122.55 MiB。仅为本机短时读测试。
- 未部署到 7072 或更换长测快照。22:39 双租户长测已运行约 145 分钟，队列当前均为 0，各自峰值 3，失败、拒绝、回滚均为 0，RSS 峰值 597.14 MiB，未到轮换时间。当前仅支持明确的单主机逻辑地址，动态切库、代理物理节点与执行计划未验证。下一步可从数据库实例反查该时间窗的应用 SQL。

### 4.40 从数据库实例反查 SQL 与百万条查询验收

- 设计、代码、构建与本机验收完成。Rust `main.rs`、`slow_sql.rs` 新增查询权限下的 `/api/sql/groups`，调用明细支持成对指定数据库引擎及实例。先按目标缩小范围再排名，按未舍入 P95、次数、服务、指纹翻页。共享 `index.html` 新增按需加载的「关联 SQL」，支持固定时间窗、按应用服务查询、调用与排名翻页、精确 Span、返回恢复、503 有限重试。新增测试脚本及夹具，更新接入、部署、设计、商业路线和中英文 README。无新增生产依赖、存储结构或默认参数变更。
- 主工程执行 `MAVEN_OPTS="-Dmaven.repo.local=$HOME/.m2/repository" bash scripts/build.sh` 和 `java -cp "agent-core/target/agent-core.jar:bridge/target/bridge.jar:dist/agent/lib/asm-9.7.1.jar" mini.apm.agent.selftest.SelfTest`，通过。Rust 使用本地 DuckDB 2.0.1，执行 `cargo fmt --check`、`cargo clippy --release --locked --offline --all-targets --no-deps -- -D warnings`、`cargo test --release --locked --offline`（27 项）和 `cargo build --release --locked --offline`，通过。新增单测覆盖不同引擎同别名、相近别名、舍入后相同 P95、完全相同 P95 和错误筛选。
- 主工程用 OTLP 测试环境运行 `python scripts/check-database-links.py --binary <release> --contrib <本机 Contrib> --pg-jar <42.7.13> --mysql-jar <9.6.0> --output <新目录>` 两轮，真实 PostgreSQL 16、MySQL 8.4 和三套指标接收器，39 个 JDBC Span。相同模板的订单库 26 次、归档库 2 次分别命中各自的调用和样本。复核租户隔离、上报角色禁止查询、时间窗、服务名、缺参拒绝与无映射排除，临时实例审计有查询 200、400、403。另运行 `scripts/check-slow-sql.py` 验证 OTLP 目标与模拟 JDBC 隔离，`scripts/check-otlp.py` 验证真实 500 的状态、RuntimeError 堆栈、请求日志、脱敏 ERROR 与双租户隔离。Trace ID `2ce0934a5ee396f4d708e6fc7527d5d3`。
- Chrome 本机临时 Rust 和 Java 实例，数据库验证使用真实采样库副本，另加 15 个模拟指纹触发第二页。1440/1280 和 390 px 中英文检查排名 12+5、调用 25+1、服务和最短耗时、空态、最慢样本、详情后退、跨实例、迟到的指标刷新、503 有无重试提示及收起取消重试。原总览、正向指标跳转和 Java 告警兼容复测通过。
- 本机 `python3 <临时目录>/scope.py baseline chain` 等命令，30 万条模拟 JDBC、31 个目标、1 万指纹、128 MiB、2 线程、1 个读连接、8 并发、每轮 12 次排名和 36 次明细。重复解析标签版本 P95 201.18 ms，目标预筛及合并提取后三轮 P95 135.25、138.35、150.98 ms，最高采样 RSS 98.75 MiB，144 次无错误。
- 百万条、16 并发初测发现单租户 8 个槽位、2 个读连接时 26/48 次被拒绝，另轮模拟客户端一次重试仍失败 1 次。单租户 16 槽位、2 个读连接 48/48 通过，P95 568.58 ms。为复测新增 `scripts/fixtures/DatabaseSqlSeed.java`、`scripts/benchmark-database-sql.py`。执行 `python scripts/benchmark-database-sql.py --binary collector-rust/target/release/mini-apm-collector --output <新目录>`，4 库轮流排名。结果在本机 `logs/sql-reverse.KbEn2n/replay/result.json`。8 槽位无重试 27/48 被拒绝；8 槽位允许一次重试，7 次重试，48/48 成功，成功 P95 1519.27 ms；16 槽位 48/48 成功，无重试，P95 670.30 ms，RSS 峰值 164.83 MiB。重试不能保证满载成功。此为合成数据短时只读测试，不代表持续混合读写能力。
- 22:51 未替换 7072 与长测快照。原本机 CA 长测运行约 158 分钟，双租户队列峰值分别为 3，拒绝、失败与回滚为零，RSS 采样峰值 611.42 MiB，尚未到轮换时间。反查要求上报明确实例别名，未验证 Quack 或动态切库。下一步补应用连接池等待与数据库异常告警。

### 4.41 可选 HikariCP 监控、超时告警与请求定位

- 设计、代码、构建及本机端到端验收完成。Java `AgentConfig`、`Pointcuts`、`Weaver`、`AgentBridge`、`HikariPools`、`MetricsCollector`、`Tracer` 和 `Span` 增加按需采集，默认关闭。复用现有指标和 Span，不增加生产依赖或存储表。Rust `main.rs`、`pools.rs`、`alerts.rs` 增加按结束时间查获取记录、按服务和实例区分告警。共享 `index.html` 增加中英文池选择、曲线、超时过滤、游标分页及告警到 Span 的定位。更新接入、设计、路线图和三个 README。
- 主工程执行 `MAVEN_OPTS="-Dmaven.repo.local=$HOME/.m2/repository" bash scripts/build.sh`、`java -cp "agent-core/target/agent-core.jar:bridge/target/bridge.jar:dist/agent/lib/asm-9.7.1.jar" mini.apm.agent.selftest.SelfTest` 通过。Rust 本机 DuckDB 2.0.1，`cargo fmt --check`、`cargo clippy --release --locked --offline --all-targets --no-deps -- -D warnings`、`cargo test --release --locked --offline`（28 项）、`cargo build --release --locked --offline` 通过。单测覆盖同名实例跨服务、无样本不恢复。
- 复用 `scripts/check-database-links.py` 的 Java 夹具准备方法，新增 `scripts/fixtures/PoolClient.java` 和 `scripts/check-hikari.py`。首轮脚本将告警状态错当成预期 HTTP 状态，修正参数后通过。用 OTLP 测试环境执行 `python scripts/check-hikari.py --binary collector-rust/target/release/mini-apm-collector --output <新目录> --recovery` 及独立 `--disabled`。双租户 HTTPS，HikariCP 5.1.0 + H2，orders 6 次获取、1 次超时，等待线程峰值 1。真实 500 等待 1208.393 ms，Trace `47bc2b04371c39cf6d6c0c96ff5e3edc`、Span `46f6d8aca983f87b` 有 SQLTransientConnectionException 栈且没有异常消息。另一次等待 352.891 ms 后返回 200，SQL 节点与获取节点同级。告警确认后不重复，一分钟窗口后恢复。stock 初始 2 次，16 线程额外 32000 次获取全部计入、无失败。跨租户不可见，等待接口审计 7 条 200、5 条 400、1 条 403。默认关闭仍有 JDBC 和 JVM 数据。
- 在独立端口执行 `python3 <临时目录>/capacity.py capacity2`，96 MiB Java 堆、18 个真实池，最多 16 个被跟踪，重名和非法名使用别名，关闭两个后另两个池补入。执行 `python3 <临时目录>/chain.py chain2`，Node 和 Python 经两级 Java 分别得到 8 个 Span（`826472d159312d5eb76bb2301a6bac2d`、`7115d5b0c6904d1ea041b924e635d6fa`），HTTP 出口与下游关系、JDBC、隔离、进程、指标、慢请求及 500 通过。按 4.40 的命令回归 `check-database-links.py` 的 PostgreSQL 16、MySQL 8.4 及 `check-otlp.py`。独立 OTLP 500 的堆栈、请求日志和脱敏 ERROR 对齐，Trace `806c6df20ca45fe47a341e6b7d10291c`。
- Chrome 执行临时 `browser.py acceptance stress`、`page-test.py pages live`、`java-pool.py legacy`，覆盖 1440、1280 与 390 px 中英文。真实库副本验证告警窗口、切池、空态、503 重试、超时过滤、曲线、精确节点与返回、规则创建。另在副本补 26 条模拟记录验证 25+3 翻页和回退。Java 收集端模拟指标显示成功，隐藏 Rust 专有操作，原 SQL、链路和告警创建可用。
- 本机微基准 `python3 <临时目录>/checkout.py bench4` 和 `python3 <临时目录>/checkout-sql.py sqlbench`，16 线程、16 连接、96 MiB 堆，两组均挂探针，按关、开、开、关各启动独立 JVM，每进程预热 2 轮再测 3 轮。单锁版纯借还吞吐初测下降约 37%，改为 32 个固定计数槽、跳过参数装箱后仍有显著开销，故改为显式开启。最终每轮 80 万次纯借还，关/开吞吐中位数 1116.5/581.8 万次每秒，获取 P95 中位数 0.500/1.417 微秒，Java RSS 峰值 156.2/163.9 MiB。每轮 25.6 万次含 H2 `SELECT 1`，关/开吞吐 223.0/215.8 万次每秒，获取至查询结束 P95 中位数 7.00/5.10 微秒，RSS 峰值 151.0/157.7 MiB。各轮波动较大，不能推断尾延迟改善或生产开销。结果和截图在本机 `logs/hikari.oGyinv/` 下的 `bench4`、`sqlbench`、`stress`、`acceptance`。
- 未更新 7072 或原 24 小时长测快照。23:11 长测约 178 分钟，双租户队列峰值各 3，写失败、拒绝和回滚均为 0，RSS 采样峰值 638.58 MiB，未到轮换时间。未验证其他池实现、Quack、长时间堆占用与真实生产负载。下一步补数据库服务端异常告警和连接池长期运行开销验收。

### 4.42 PostgreSQL 和 MySQL 服务端峰值告警

- 设计、代码、构建、本机端到端验收完成。Rust 新增 `database_alerts.rs`，修改 `main.rs`、`alerts.rs`。支持目标库 PostgreSQL 连接数、MySQL 已连接线程与运行线程三种独立规则，按实例和时间窗批量判断，不新增依赖、采集项、表或常驻任务。共享 `index.html` 增加中英文摘要、峰值时刻、规则新建与编辑、事件回查，单独绘制 MySQL created 序列。更新设计、路线图、部署与生产接入说明、中英文 README 和主工程 README。
- 主工程 `MAVEN_OPTS="-Dmaven.repo.local=$HOME/.m2/repository" bash scripts/build.sh`、`java -cp "agent-core/target/agent-core.jar:bridge/target/bridge.jar:dist/agent/lib/asm-9.7.1.jar" mini.apm.agent.selftest.SelfTest` 通过。Rust 本机 DuckDB 2.0.1，`cargo fmt --check`、`cargo clippy --release --locked --offline --all-targets --no-deps -- -D warnings`、`cargo test --release --locked --offline`（29 项）、`cargo build --release --locked --offline` 通过。单测覆盖同名跨引擎、同目标多窗口、边界、未来、过期、无效和歧义采样。
- 扩展 `scripts/check-database-links.py` 和 `scripts/fixtures/DatabaseClient.java`。主工程 OTLP Python 环境运行 `python scripts/check-database-links.py --alerts --binary collector-rust/target/release/mini-apm-collector --contrib <本机 Contrib 0.138.0> --pg-jar <42.7.13> --mysql-jar <9.6.0> --output <新目录>`。双租户 HTTPS，真实 PostgreSQL 16 和 MySQL 8.4，各 4 个并发等待请求。首轮脚本通过后外层 zsh 对只读变量 status 赋值导致退出码 1，改用 rc 后再跑两轮均退出 0。最终三项峰值分别为 5、5、6，各与原始采样一致，未触发另一库和另一租户，确认后无重复，约 60.5 秒后均恢复。审计中无效规则 7 条 400、查询角色管理 1 条 403。测试容器已退出。另执行 `python scripts/check-hikari.py --binary <release> --output <新目录>`，32,000 次借用、500、告警及租户隔离通过。
- 本机 Chrome `python3 <临时目录>/browser.py acceptance final`，使用关闭后的真实样本库副本，分别在中英文 1440/1280、390 px 验证事件原始窗口、峰值、图例、键盘、规则精确回填、创建、筛选、503 手动重试、SQL 调用 25+1 翻页、详情及后退。初次导航等待 load 超过 5.5 秒，改等 DOMContentLoaded 并保留控件断言，完整复验通过。另跑 `java-pool.py legacy` 和 `pool-browser.py pool-ui pool`，Java 原有规则与 Rust HikariCP 页面通过。
- 合成数据短测 `python3 <临时目录>/bench.py before first 100` 和 `python3 <临时目录>/bench.py after first 100`，在独立副本使用 100 个 MySQL 实例，各 2,500 次采样，每个时间点 4 类线程，共 100 万点。100 条 connected 规则，24 小时查询窗口，阈值 27，读数为采样序号取模 30，DuckDB 128 MiB、2 线程、1 读连接。先对全部匹配实例分组的版本 7 次评估中位数 250.25 ms，采样 RSS 峰值 217.27 MiB。改为按去重后的实例与种类预筛，按目标编号与时间聚合，结果 54.31 ms、108.20 MiB。两版首次均触发 100 条，之后 6 次均无重复。数据和截图在 `mini-apm/logs/db-alerts.DOQV69/` 下的 `before`、`after`、`optimized`、`acceptance`，不代表生产持续混合负载表现。
- 未部署到 7072，未更换双租户证书轮换长测快照。23:42 原长测进程运行约 208 分钟，各流响应均为 200，上报 P95 上界 74 ms，查询 P95 上界至多 34 ms，队列峰值各 3，写失败、拒绝及回滚均为 0，RSS 峰值 638.58 MiB，未到轮换时间。当前 PostgreSQL 仅对配置的数据库计数，采样间隔内的峰值可能漏采，未验证 Quack。下一步补高并发下的写入排队与规则评估互相影响测试，以及探针长时间内存验收。

### 4.43 告警与遥测写入隔离

2026-12-13，设计、代码、构建、内嵌模式本机端到端验证完成。未替换 7072 或正在长测的版本。

- Rust 新增 `collector-rust/src/alert_queue.rs`，修改 `writer.rs`、`main.rs`。每租户复用同一个 DuckDB 实例，独立串行执行评估、规则、确认与静默操作，默认最多等候 8 项。设 `MINI_ALERT_QUEUE_CAPACITY=0` 或选用 Quack 时共用原写队列。状态新增 `telemetryTiming`、`telemetryBatches`、`alertExecution`。共享 `index.html` 在「系统与存储」展示队列耗时和压力，不增加请求、表或依赖。同步设计、生产说明和主工程 README。
- 主工程 `MAVEN_OPTS="-Dmaven.repo.local=$HOME/.m2/repository" bash scripts/build.sh`、`java -cp "agent-core/target/agent-core.jar:bridge/target/bridge.jar:dist/agent/lib/asm-9.7.1.jar" mini.apm.agent.selftest.SelfTest` 通过。Rust 使用 DuckDB 2.0.1，`cargo fmt --check`、`cargo clippy --release --locked --offline --all-targets --no-deps -- -D warnings`、`cargo test --release --locked --offline`（31 项）、`cargo build --release --locked --offline` 通过。覆盖评估快照期间提交遥测、队列满、取消、排队超时、派发后断开、事务回滚与连接复用。
- 新增 `scripts/fixtures/AlertLoadSeed.java` 和 `scripts/benchmark-alert-writes.py`。按[并发压测命令](production-ingest.md#告警与写入并发压测)在独立回环端口测试。每轮 100 万合成指标、100 条规则、40 次人工评估，16 写、2 查，共 10,000 条链路、80,000 个 Span，100 个告警事件，无重复，常规负载写失败、拒绝、回滚与结束积压均为 0。最终 release 两种配置的单轮数据如下。

| 配置 | 链路/秒 | 写 P95 / P99 ms | 查 P95 ms | 写队列峰值 | 采样 RSS 峰值 MiB |
|---|---:|---:|---:|---:|---:|
| 共用 | 528.19 | 74.44 / 93.76 | 9.73 | 17 | 262.78 |
| 独立 | 576.34 | 35.24 / 52.21 | 13.18 | 16 | 280.34 |

- 本机目录 `mini-apm/logs/writes.mVqsMV/`。含开发中不同构建的四组短测，共用（before、paired1、paired4、shared-final）与独立（after、paired2、paired3、isolated-final）的写 P95 中位数分别约 77.70 和 36.16 ms。paired2 的独立队列写 P95 为 116.45 ms，高于配对的 89.12 ms。查询 P95 中位数由约 12.70 升至 15.54 ms。队列隔离仍受共享资源影响，不能据此推断生产容量。最初仅关闭人工评估仍触发定时规则，已在 `--evaluations 0` 时禁用夹具规则，复测事件为 0。最终 `--saturate`（burst-final）用 1 个等待席位，32 次并发评估有 2 次成功、30 次 503 且带 `Retry-After: 1`，同时重发的 16 条链路均成功且未重复，两个队列排空。另以 `--shared --requests 1000 --evaluations 4` 验证脚本模式检查。
- OTLP Python 环境运行 `scripts/check-missing-metrics.py --binary <release> --contrib <本机 Contrib> --output <新目录>` 和 `scripts/check-database-links.py --alerts --binary <release> --contrib <本机 Contrib> --pg-jar <42.7.13> --mysql-jar <9.6.0> --output <新目录>`。双租户 HTTPS 下停止主机采集约 87 秒后自动触发，抑制、确认、恢复、隔离通过。真实 PostgreSQL、MySQL 三项峰值分别为 5、5、6，告警恢复、去重、隔离均通过。
- `python3 scripts/benchmark-quack.py --backend embedded --collector-bin collector-rust/target/release/mini-apm-collector --requests 1000 --workers 16` 验证强制重启、冲突回滚及重试去重，加入 1,200 Span 大请求后共 1,002 条链路、9,208 个 Span。两次运行 `java -cp 'collector/target/collector.jar:collector/target/lib/*' mini.apm.collector.storage.JsonlMigrator "$PWD/data" <新库路径>`，首次导入进程 46、链路 105、指标 18,547、事件 46，失败 0。第二次全部跳过，`shasum -a 256 -c` 四个原文件均通过。
- 真实 Chrome 执行临时脚本 `python3 system.py ui-final`、`python3 browser.py compat-final sample`、`python3 java-pool.py jcompat`。中英文 1440/1280 和 390 px 验证独立与共用模式显示、无样本、503 保留与重试、告警筛选、SQL 25+1 翻页、详情和后退。Java 旧接口隐藏新面板。首次耗时断言沿用了早先的状态，改为核对页面当次响应后通过。首次兼容性脚本完成断言后关闭 Chrome 卡住，停止该测试驱动后独立重跑退出 0。
- 00:08 原双租户长测运行约 234 分钟，各流响应均为 200，上报和查询 P95 上界分别为 78、36 ms。队列峰值各 3，写失败、拒绝及回滚均为 0，RSS 峰值 638.58 MiB。尚未到中途换证时间。缺少本机 Quack 扩展，本轮未测远程模式。下一步在多租户持续负载下评估每租户额外连接和应用探针的内存峰值。

### 4.44 Java 探针内存保护和链路合批

2026-12-13。设计、代码、离线构建完成，Java 与 Rust 内嵌模式通过本机功能验收。M5 的业务开销目标仍在验收。所有测试用独立进程、临时令牌和新目录，结果位于 `mini-apm/logs/probe.Jpq7wZ/`。

- Java 新增 `ExportBuffer.java`，修改 `AgentConfig.java`、`Exporter.java`、`MetricsCollector.java`、`trace/Tracer.java`、`util/Reflect.java` 和 `scripts/build.sh`。条数与字节共同限制待发、已取出和重试中的报文。按堆规划上限，为错误和慢请求预留 1/8，重试复用 gzip，停机最多等导出线程 1500 ms。增加导出指标，移除业务线程的队列丢弃日志，HTTP 出口读取状态后释放连接引用。反射缓存按 Class 隔离。Rust `main.rs` 和 `writer.rs` 增加内嵌模式链路批量协商、校验和入队，复用现有事务与去重逻辑。无新增依赖或表。同步主工程 README、设计和[部署验收说明](production-ingest.md#java-探针内存与断连验收)。
- 主工程 `MAVEN_OPTS="-Dmaven.repo.local=$HOME/.m2/repository" bash scripts/build.sh`、`java -cp "agent-core/target/agent-core.jar:bridge/target/bridge.jar:dist/agent/lib/asm-9.7.1.jar" mini.apm.agent.selftest.SelfTest` 通过。Rust 使用 DuckDB 2.0.1，`cargo fmt --check`、`cargo clippy --release --locked --offline --all-targets --no-deps -- -D warnings`、`cargo test --release --locked --offline`（31 项）、`cargo build --release --locked --offline` 通过。首次格式检查失败，格式化修改文件后重跑通过。
- `javac --release 17 -cp agent-core/target/agent-core.jar -d "$work" scripts/fixtures/{ExportBufferCheck,ExportBatchCheck,ReflectReloadCheck}.java` 后以 `java -Xmx128m -ea -cp "${work}:agent-core/target/agent-core.jar" <类名>` 运行 `mini.apm.agent.ExportBufferCheck`、`mini.apm.agent.ExportBatchCheck` 和 `ReflectReloadCheck`。首轮 zsh 类路径插值失败，改为显式花括号。初版队列将超大中文报文误计为容量不足，改为编码前按 UTF-8 精确预留。并发、上下限、重试体一致、413 回退通过。64 次同名类重载从只正确读取 1 个、GC 后仍保留 1 个加载器改善到全部正确、保留 0 个。
- `python3 scripts/check-agent-buffer.py --output <新目录>`，分别用旧构建加 `--agent <旧版> --baseline`、新版默认接收端、新版加 `--batch`。JDK 21、G1、128 MiB 堆、16 并发各发 1 万次真实 Spring Boot 请求，接收端连续 30 秒返回 503。业务请求均成功，表中丢弃数覆盖所有遥测。RSS 每 200 ms 采样，保留堆在故障末期执行 `jcmd GC.run` 后读取。

| 目录 | 模式 | 业务 P95 ms | RSS 峰值 MiB | 保留堆 MiB | 容量 / 投递失败丢弃 |
|---|---|---:|---:|---:|---:|
| before | 旧探针 | 4.24 | 264.00 | 52.84 | 旧接口无分类 |
| old2 | 旧探针复测 | 4.01 | 244.70 | 52.91 | 旧接口无分类 |
| legacy | 新探针，逐条 | 5.11 | 238.02 | 19.91 | 9192 / 25 |
| outage-batch | 新探针，协商合批 | 3.66 | 208.11 | 19.96 | 9193 / 25 |

- 新版两种模式在普通额度饱和后访问不存在的库存 ID，均收到真实 500。恢复后分别在 0.93、0.63 秒内核对堆栈、队列归零和后续 JDBC 链路。第二次让接收端 6 秒不响应，进程分别在 1.89、1.97 秒内退出，日志各有 41 条未确认。限制积压会损失遥测，持续故障或错误风暴仍可能丢弃异常。预算不覆盖业务 JVM 全部内存。
- `python3 scripts/check-trace-batch.py --binary collector-rust/target/release/mini-apm-collector --output <新目录>` 通过。首轮错误版本在读取请求体前返回，复用 HTTP 连接时报 BrokenPipe。改为读完有界请求体再拒绝，双租户 HTTPS 复测通过。查询角色写入 403，伪造租户字段无效，非法批次无部分提交。最大 64 条重发去重、SQL 归一化、冲突 503 整批回滚、恢复后共 67 条链路和 536 个 Span。
- 临时 `python3 e2e.py cross` 连接独立 HTTPS Collector。首次复验遇 8082 被对照测试占用，等待前一测试结束并修正端口预检查后通过。Node 和 Python 到订单、库存的两条链路各 8 个 Span，校验 JDBC 归属、出口父子和时间顺序。M1 隔离、四个进程、JVM 和导出指标、慢请求正常。真实 500 的 Trace ID 为 `5f89e544d3373f24cbb90a1a533de52f`、Span ID 为 `a97d620dd23d089a`。调用 `ship-tomcat-access.py`、`ship-application-errors.py` 导入请求日志和应用 ERROR，按两种 ID 与状态码、异常堆栈匹配，另一租户无数据。
- `python3 scripts/benchmark-tenants.py --binary collector-rust/target/release/mini-apm-collector --seconds 120 --output <新目录>` 在增加链路合批前运行。双租户 HTTPS、16 写 4 查，25,472 条链路，6,370 条请求日志和 6,370 条应用错误，2,077 次查询和 24 次评估。计时段无错误，链路和查询 P95 分别为 107.80 和 85.42 ms，RSS 峰值 468.84 MiB。两个写队列峰值各 8，结束时无积压、失败、拒绝或回滚。此轮含其他本机测试活动。
- 新增 `scripts/LoadGen.java` 和 `scripts/check-agent-overhead.py`。临时对照脚本 `stable.py stable`、`single.py single` 及主工程 `python3 scripts/check-agent-overhead.py --output <新目录>` 同机测试。一个无探针 demo-order 和一个挂探针的 demo-order 轮流访问同一无探针 demo-stock。业务进程 G1、128 MiB 堆、4 个活动处理器、`-Dhttp.maxConnections=32`。Rust 内嵌模式 256 MiB、2 线程、合批等待 0 ms。普通请求采样率 10%，慢阈值 800 ms。两组各预热 15,000 次，再按无、有、有、无交替三轮。每段预热 5,000，正式 10,000，16 并发。P99 取六段中位数，排空时间从压测段结束计到收到更新的空队列指标，含 1 秒采样和 600 ms 轮询，不能等同于最后一条写入的延迟。

| 目录 | 发送方式 | 普通采样 / 200 | 无探针 P99 ms | 有探针 P99 ms | 增幅 | 观察到排空的中位数 |
|---|---|---:|---:|---:|---:|---:|
| single | 同一构建，batch.size=1 | 19 | 1.7235 | 2.0685 | 20.02% | 16.505 s |
| stable | 默认合批 | 17 | 4.389 | 4.947 | 12.71% | 1.22 s |
| overhead | 默认合批，正式脚本 | 17 | 3.3355 | 4.224 | 26.64% | 1.23 s |

- 三组均保留 5 次错误和 3 次慢请求，正常负载导出丢弃计数为 0。overhead 中累计成功合批 10,404 条，GC 后无探针 16,693 KiB、有探针 17,200 KiB。**业务 P99 增幅仍超过 10%，M5 未通过。** 早期短测受预热影响明显，逐条版本曾在等待排空时超时，停机剩余 692 条未确认，延长观察并记录排空耗时后完成。批量初跑与编译重叠时 P99 增幅 52.07%。另一次对照组连接演示库存时出现 BindException 并返回 500，已将两组演示 JVM 的空闲 HTTP 连接数上限统一为 32 后重跑，未修改系统设置。不同轮次的无探针延迟波动大，不能用跨轮绝对 P99 推断合批的开销。
- 00:48 原双租户 24 小时长测仍在运行，已约 274 分钟，各流响应均为 200，上报和查询 P95 上界分别为 84、40 ms。两租户队列峰值各 3，无写失败、拒绝、回滚，RSS 峰值 638.58 MiB。尚未到换证时间。未替换 7072，未实测 Quack。本轮未限制采集中的整个 Span 树，也未变更 Node、Python 缓冲策略。下一步对应用热点分段采样和定位 P99 抖动，验证单请求极多 JDBC 调用时的内存边界。

### 4.45 Java 单请求采集上限与对象分配

2026-12-13。设计、代码、离线构建和本机端到端回归完成，M5 业务 P99 仍未通过。使用独立进程，结果在 `mini-apm/logs/spans.EA48Uj/`。未替换 7072，未改收集端、数据表、界面或 Node/Python 探针。

- `AgentConfig.java`、`scripts/build.sh` 新增 `trace.max.spans`。默认每个 Java 请求最多 256 个节点，含根，范围 1–1024。`trace/Tracer.java`、`trace/Span.java` 先判断节点额度，再读取 SQL 或创建 HTTP 出口。按进入顺序写出节点，标签改为紧凑键值数组。HTTP 方法与 URL 限长。`Exporter.java`、`ExportBuffer.java`、`util/Json.java` 复用单条预算及 UTF-8 计数，超限保留根和完整节点前缀。`MetricsCollector.java` 增加截断链路和省略节点的累计计数。`util/Ids.java` 固定宽度写出 ID，`util/Reflect.java` 按参数数量复用缓存键和空参数数组。同步设计、主工程 README 和[验收说明](production-ingest.md#验证单请求节点上限)。
- 主工程按 4.44 的 Maven 离线构建命令、SelfTest、ExportBufferCheck、ExportBatchCheck、ReflectReloadCheck 重跑通过，64 个类加载器均可释放。`git diff --check` 通过。
- 临时 `bash "$w/record" before`、`bash "$w/record" after` 给 check-agent-overhead 的挂探针订单进程开启 JFR，`jfr print --events jdk.ObjectAllocationSample,jdk.ExecutionSample --stack-depth 28` 后按 HTTP 工作线程和首个探针栈帧汇总。4.44 构建与本轮第一版（调整反射前）的分配样本权重合计分别约 552.4、135.7 MiB，ID 相关分别约 232.2、16.1 MiB。样本权重有误差，不代表进程峰值或存活堆，录制轮不作 P99 验收。
- 新增 `scripts/fixtures/TraceAllocationCheck.java`，按验收说明用 `javac --release 17` 编译，`java -Xmx64m` 分别加载旧包加 `--baseline`、当前包。直接调用 Tracer，采样率为 0，预热后按 5 万次单 SQL 和 50 次万 SQL 请求读取 ThreadMXBean。平均分配分别从 3372 降到 856 字节、从 9904105 降到 51560 字节。后者只记录 255 个 JDBC 节点，旧版为 10000 个。关闭采样的模拟结果仅反映调用线程分配，不能代替真实 HTTP。
- 新增 `scripts/check-span-limit.py`、`scripts/fixtures/SpanLimitClient.java`。用已有 OTLP 虚拟环境运行 `python scripts/check-span-limit.py --binary collector-rust/target/release/mini-apm-collector --output <新目录>`，分别省略参数或加 `--limit 32`、`--limit 0`、`--limit 5000`。96 MiB 堆、单 Tomcat 线程、真实 H2。首次误以为 SQL 注释会原样返回，改为验证入库后去除注释及按字节截断。最终 default3、small2、root2、upper2 通过。实际执行一万次查询后 500，状态与堆栈含完成数，保留节点 256、32、1、1024，省略 9745、9969、10000、8977。含中文和表情符号的 SQL 在 128 KiB 队列配置下保留 146 个节点，省略 110 个。恰到上限、超一条、后续请求、父 ID、累计计数和无导出丢弃均已验证。测试环境 urllib3 提示 LibreSSL 版本警告，本机 HTTPS 查询通过。
- 临时 `python3 "$w/e2e.py" cross2` 校验 M1、四服务进程、JVM 指标、慢请求与租户隔离。Node、Python 各经 Java 订单和库存服务产生 8 个节点，JDBC 归属、EXIT 父子与时序正确。真实 500 的 Trace ID `9a7c65787831ee110a0721781203ea63`、Span ID `58a50bb1016f00f6`，堆栈、请求日志、应用 ERROR 均匹配。`python scripts/check-hikari.py --binary <同上> --output <新目录>` 默认和 `--disabled` 均通过，含 16 线程 32000 次获取和超时 500。
- `python3 scripts/check-agent-buffer.py --batch --output <新目录>` 初版与连接池压测重叠，业务 P95 23.77 ms。最终构建独立复测 outage2，16 并发一万次请求，连续 503 约 30.39 秒，业务 P95 4.39 ms，RSS 峰值 199.91 MiB，GC 后堆 20.05 MiB。队列最高 3671891 / 4194304 字节，容量丢弃 9196，投递失败 25，超大 0。恢复后 0.94 秒观察到 500 堆栈及队列归零，接收端卡住时 1.90 秒退出。
- `python3 scripts/check-agent-overhead.py --output <新目录>` 使用 4.44 相同参数，每种模式六段各一万次，16 并发，取各段分位数的中位数。四轮均保留 5 次错误和 3 次慢请求，导出丢弃为零，最长 1.24 秒观察到排空。

| 目录 | 版本 | 普通采样 / 200 | 无 / 有探针 P95 ms | 无 / 有探针 P99 ms | P99 增幅 |
|---|---|---:|---:|---:|---:|
| run1 | 调整反射前 | 17 | 1.2935 / 1.6755 | 3.7175 / 3.892 | 4.69% |
| run2 | 调整反射前 | 21 | 1.815 / 2.2035 | 4.017 / 6.8345 | 70.14% |
| run3 | 最终构建 | 16 | 1.6665 / 2.3555 | 5.3675 / 6.7025 | 24.87% |
| run4 | 最终构建 | 26 | 1.8995 / 2.3435 | 4.9945 / 7.786 | 55.89% |

- P99 增幅未稳定低于 10%。后续在隔离负载下分段记录 GC 暂停、CPU、请求和发送时序，区分在途请求处理与同机收集端争用。节点数只限制单请求，截断可能丢失跨服务出口，不能保证高并发下 JVM 不发生 OOM。01:02 原双租户长测运行约 289 分钟，各流均为 200，写入和查询 P95 上界 88、43 ms，两队列峰值各 3，写失败、拒绝、回滚均为 0。尚未到换证时间，未实测 Quack。

### 4.46 内嵌链路写入与轻量状态查询

2026-12-13。本机设计、代码、离线构建、端到端和短测完成。M5 P99 未稳定通过，24 小时验收仍在进行。测试使用 `mini-apm/logs/writes.TWyorG/`。保留已有 7072 和所有历史文件，未部署生产或提交。

- Rust `ingest.rs`、`writer.rs`、`main.rs` 在内嵌模式核实两张表主键，链路和节点直接追加。追加失败回滚后，用原有路径整批核对重传与冲突。单实例更新时间复用参数化 SQL。增加直接写入及回退批数，新增 `GET /api/system/status?light=true`，避免占用读连接和统计全库。未改表结构。Quack 保持原路径，本机原扩展目录已失效，未重新实测。
- Java `AgentConfig.java`、`ExportBuffer.java`、`Exporter.java`、`scripts/build.sh` 增加可选合批等待。仅在协商成功后由导出线程等待，重要链路、指标、队列压力和关闭均会唤醒。默认 0 毫秒。扩展 `ExportBufferCheck.java`、`check-agent-overhead.py`、`check-trace-batch.py` 及 `benchmark-rotation-soak.py`，同步设计、主工程 README 和[部署验收说明](production-ingest.md#告警队列与写入耗时)。
- 按 4.44 的 Maven 离线构建和 SelfTest 命令，重跑 ExportBufferCheck、ExportBatchCheck、ReflectReloadCheck，通过等待到期、提前唤醒、容量、关闭、重试降级和类卸载验证。Rust 在 `collector-rust` 使用本机 DuckDB 2.0.1，`cargo fmt --check`、`cargo clippy --release --locked --offline --all-targets --no-deps -- -D warnings`、`cargo test --release --locked --offline`（32 项）和 `cargo build --release --locked --offline` 通过。测试覆盖缺任一主键时退回原路径。下文 `$bin` 为 `collector-rust/target/release/mini-apm-collector`。
- `python3 scripts/check-trace-batch.py --binary "$bin" --output <新目录>` 通过。两租户独立状态、轻量查询未登录 401、写入身份 403。64 条整批重传，已存在的根和新增根下的子节点冲突均整批回滚。2 次直接写入，4 次回退，其中 2 次最终拒绝。最终 67 条、536 个节点。
- `python3 scripts/benchmark-quack.py --backend embedded --collector-bin <二进制> --requests 10000 --workers 16`。开始前保留旧二进制，与新版依次在回环地址测试，每条 8 个节点，并行轮询链路列表。紧接旧版的首轮新版测试遇到客户端端口分配错误 Errno 49，确认 TIME_WAIT 下降后用相同参数重跑。未调整系统网络参数。两版重启恢复、重复写入、不同内容冲突、1,200 节点大链路重发均通过。最终各 10,002 条链路、81,208 个节点。以下单次本机样本包含其他后台负载。

| 结果 | 吞吐 条/秒 | 写入 P95 ms | 查询 P95 ms | Collector RSS 峰值 MiB |
|---|---:|---:|---:|---:|
| legacy.json | 523.89 | 42.60 | 15.18 | 226.08 |
| new2.json | 879.04 | 20.19 | 9.48 | 147.73 |

- `java -cp 'collector/target/collector.jar:collector/target/lib/*' mini.apm.collector.storage.JsonlMigrator "$PWD/data" <新库>` 连跑两次。首次导入进程 46、链路 105、指标 18,547、事件 46，失败 0。第二次全部跳过。`shasum -a 256 -c` 四个源文件不变。
- `python3 scripts/check-agent-overhead.py --output <新目录>` 使用 4.45 相同负载。带 `--diagnostics` 时每段另计含预热、排空及状态查询的 CPU 时间。旧版 before、只改 Rust 的 after、再开启 20 ms 等待的 combined，挂探针的各段收集端 CPU 中位数为 755、405、310 ms，提交遥测批次中位数为 37.5、108、47。压测子进程退出后首次读取链路增量中位数为 591、1515、1460.5，排空后为 1468、1515、1480.5。三轮业务 P99 增幅为 -15.38%、-1.62%、203.21%，combined 期间旧长测发生超时。20 ms 等待未见稳定延迟收益，保留可选开关。去掉诊断后复测如下。

| 目录 | 合批等待 ms | 普通采样 / 200 | 无 / 有探针 P99 ms | 增幅 |
|---|---:|---:|---:|---:|
| check1 | 20 | 27 | 4.994 / 7.776 | 55.71% |
| check2 | 20 | 23 | 4.6555 / 5.7335 | 23.16% |
| final1 | 0 | 20 | 6.165 / 5.311 | -13.85% |
| final2 | 0 | 22 | 6.302 / 9.5605 | 51.71% |

- 各轮 5 次异常和 3 次慢请求均保留，正常导出未丢弃。临时 `python3 e2e.py crossFinal` 在新版隔离 HTTPS 实例验证 Node 和 Python 各 8 个节点的跨语言父子、时间与 JDBC 归属，M1、四进程、指标、慢请求和租户隔离通过。500 的 Trace ID `fca15a4df521e8b07693136b8a1cd37d`、Span ID `7afe9affb608c562` 与堆栈、访问日志、应用 ERROR 匹配。`python3 scripts/check-agent-buffer.py --batch --output <新目录>` 故障 30.43 秒，1 万次请求业务 P95 11.39 ms，RSS 峰值 218.45 MiB，队列最高 3672486 / 4194304 字节。容量丢弃 9197、发送丢弃 25，恢复后 0.51 秒核对 500 与排空，停机 1.95 秒。该轮与 Rust 构建有重叠。
- OTLP 虚拟环境运行 `scripts/benchmark-otlp-mixed.py --binary "$bin" --output <新目录> --otlp-port <空闲端口> --seconds 30`。16 并发共 61,504 个 Span、61,504 条日志、65,348 个指标点，6204.42 条记录/秒，P95 88.10 ms。两租户写队列峰值各 8，最终排空，计数一致，无失败、拒绝、回滚或重连，RSS 峰值 281.19 MiB。
- 原 `rotation-redis.71vkDh` 长测进程已退出。最后进度 17964.29 秒，`supervisor.log` 记录轮询完整状态时 socket 读取超时，未到换证时间。不能据此断言超时由全库计数引起。在该次停止后的库副本（211,681 条链路，1,693,448 个节点）用临时 `status.py` 交替查询各 16 次，轻量和完整状态中位数分别为 0.939、41.7015 ms。长测改用轻量采样，仍以完整计数收尾。状态超时会单列并使监控验收失败，业务流和换证继续执行。
- 首次短测使用系统 LibreSSL 校验证书失败，改用 `--openssl /opt/homebrew/opt/openssl@3/bin/openssl`。24 秒双租户测试在第 12 秒换证，各租户最终 290 条、2,320 个节点、两类日志各 74 条，均通过。用临时 `fault.py` 注入一次监控超时，18 秒测试完成换证，业务通过，监控失败，整体未判通过。
- 01:18:31 用新版二进制快照在 61322 启动 `python3 scripts/benchmark-rotation-soak.py --seconds 86400 --rotate-after 43200 --rate-per-tenant 12 --sample-seconds 10`，另指定上述 OpenSSL、独立目录与 7072 双租户收尾脚本。北京时间 12 月 13 日 13:18:31 计划换证，14 日 01:18:31 计划结束。脚本和收集端 PID 35923、35943，进度在 `logs/writes.TWyorG/soak-24h/progress.json`。提前单独执行 `preflight/final-500.py`，现有 7072 两租户的真实 500 各自匹配状态、堆栈、请求日志、应用 ERROR 和审计，交叉读取链路 404 且日志为空。此项不代替全天结束后的复验。
- 下一步核对换证窗口、全天计数和收尾回执。在独立压测机分离负载生成与收集端，继续定位业务 P99 波动。尚未验证生产证书或外部合规审计归档。

### 4.47 Node.js 和 Python 探针内存保护与长连接

2026-12-13。设计、代码、离线构建、端到端与本机断连测试完成。输出位于 `mini-apm/logs/poly.Z3nLyF/`。没有变动存储、界面和 7072 实例。

- 修改 `node-agent/mininode.js`、`python-agent/mini_python/__init__.py`。按本地入口组装报文，同一上游 Trace ID 的多次入口各有自己的根。Python 成功解析请求头后读取父 ID，EOF 不创建入口。Node.js 保留 URL 和 options 组合的请求头。未完成的出口加标记。每个请求默认 256 个节点，裁剪标记与 Java 对齐。普通请求可选采样，慢请求和错误优先。Python 在 macOS 统一峰值 RSS 为 KiB。
- 两探针均限制报文条数与 UTF-8 字节数，默认 8192 条、2 MiB，含在途与重试。Node.js 使用异步压缩和独立连接池，Python 后台线程负责注册和导出。每进程至多一个上报请求。增加合批协商、重试、413 回退、错误预留和导出指标。小内存配置与适用范围见[多语言验收](production-ingest.md#多语言探针队列与断连验收)。同步设计及主工程 README。
- 新增 `scripts/check-polyglot-buffer.py` 和 `scripts/fixtures/ProbeClient.js`、`scripts/fixtures/probe_client.py`。旧版本快照用临时 `python3 before.py` 重放 3 个入口，Node.js 丢失自定义头、把 EXIT 当作本地根并合并了两次入口。Python 首次请求未继承父 ID，后续请求取到前一次的头，关闭时多报一次。新版在同一长连接上逐条核对入口和出口 ID、HTTP 状态以及下游实际收到的 traceparent，通过。
- `node --check` 检查探针与夹具，`python3 -m py_compile` 检查探针、演示、夹具与验收脚本。按 4.44 重跑离线构建和 Java SelfTest 通过。`git diff --check` 通过。
- `python3 scripts/check-polyglot-buffer.py --output <新目录>` 使用 Node.js 22.15.0 和 Python 3.9.6，先加 `--requests 400 --seconds 3` 快测，再按默认各 1 万次、16 并发，128 KiB 额度，普通入口 URL 带 2048 字符。模拟 503 持续至少 30 秒，故障结束前发真实 500，恢复后核对根状态、后续出口和队列归零。指标丢弃数是所有遥测报文之和，含故障期间生成的指标，不能直接等同请求丢失数。RSS 按约 100 ms 采样，含应用和运行时。以下是两个独立应用的本机数据，不用于比较语言优劣。

| 探针 | 请求成功 | 业务 P95 ms | 进程 RSS 峰值 MiB | 导出字节峰值 | 容量 / 发送丢弃 | 恢复至确认排空 s |
|---|---:|---:|---:|---:|---:|---:|
| Node.js | 10000 | 2.590 | 61.86 | 114662 | 10030 / 25 | 0.34 |
| Python | 10000 | 4.933 | 20.70 | 113677 | 9975 / 25 | 0.82 |

- 调用链路数与字节两种裁剪测试各执行 100 次 HTTP 出口，两项合计省略 105 个节点。两端均通过重试压缩体一致、合批协商与 413 逐条回退、保留错误和注册卡住时正常启动退出验证。另加 `--unsampled`，采样率 0，30 个普通入口均未上报，慢和 500 各保留一次。
- 临时 `python3 https.py actual` 连接独立双租户 HTTPS Rust 收集端，Python 演示 16 并发出现 ConnectionResetError。在无探针下用临时 `python3 listener.py` 独立复现（1,000 次新连接仅 158 次成功）。`python-agent/demo/app.py` 将监听队列从 5 调至 128，支持 HTTP/1.1，空闲超时 10 秒。仅影响演示应用。独立复测成功 1,000 次。
- `python3 https.py actual2` 重跑。两探针各 16 并发 1,000 条带上游 ID 的请求，逐组比对 HTTPS API 增量与节点数，抽查首、中、末父节点。每组成功合批 999 条，峰值 414679 / 406898 字节，导出错误和丢弃均为 0，队列归零。Node、Python 经 Java 订单和库存的链路分别为 `226a95dbe48ef7190549b1a25fb5b551` 与 `9e2c2cbbcddb40c2b22a018a6a01432d`，各 8 个节点，JDBC 归属、EXIT 父子、时间顺序正确。M1、四进程、JVM 和探针指标、慢请求及租户隔离通过。Java 真实 500 的 Trace ID `84aa8d9b33dbd3cac845c8125e9b5c44`、Span ID `5fd1c7c64a44bf07` 与堆栈、请求日志、应用 ERROR 匹配。
- 01:52 检查原长测 PID 35923、35943 均存活，运行 2055 秒，各租户 203 次状态采样无失败，业务流响应均 200，队列峰值各 2，无写入失败、拒绝或回滚。尚未到轮换时间。队列限额不能保证整个应用不会 OOM，退出时未确认的遥测可能丢失。尚未验证 Node fetch 或 ASGI。下一步继续定位 Java 业务 P99，核对长测与换证回执。

### 4.48 Node.js Fetch 与 Python ASGI

2026-12-13。设计、实现、构建、独立 HTTPS 收集端与并发回归通过。输出在 `mini-apm/logs/async.AhD7xW/`。未替换 7072，未变更存储、界面或长期压测实例。

- `node-agent/mininode.js` 复用原 HTTP 出口的节点限额和结束逻辑，支持内置全局 Fetch。只复制请求头，保留调用方原始对象、流和取消信号。临时 `node check-request.js` 复测了 Request 作为第二参数、原型上的选项和流式 POST，请求方法、业务头、正文与未挂探针时一致。
- `python-agent/mini_python/__init__.py` 用 ContextVar 隔离并发请求，在入口结束时解除对子节点的引用。跨线程追加与结束用同一把请求级锁。新增 `asgi.py` 的可选中间件及 `httpx.py` 的可选异步传输层。ASGI 只在发送成功后记状态，取消和异常继续抛出，栈只记录类型和函数名、行号。新增三条路径省略查询串。更新设计 5.9、主工程与根目录中英文 README 和[接入说明](production-ingest.md#nodejs-fetch-与-python-asgi)。
- 初版启动时读取 Headers 属性触发了 Undici 加载。改成仅检查属性是否存在。临时 `python3 rss.py` 按轮换顺序分别启动三种版本各 10 次，加载探针后立即读取 `process.memoryUsage().rss`。改动前、提前加载版、最终版中位数分别为 40.99、46.46、41.01 MiB。仅代表本机进程启动快照。
- `node --check` 检查探针与夹具，`python3 -m py_compile` 检查探针、夹具与验收脚本。按 4.44 执行 `bash scripts/build.sh` 和 Java SelfTest，均通过。`git diff --check` 通过。
- 新增 `scripts/check-async-probes.py` 及 `scripts/fixtures/AsyncClient.js`、`asgi_client.py`、`asgi_lifecycle.py`。用没有 FastAPI、HTTPX 和 Uvicorn 的独立解释器运行 `scripts/check-async-probes.py --output <新目录> --lifecycle-only`，夹具用 `-S` 禁用 site。验证发头前异常、取消、未完成响应、尾部、分离任务、重复包裹，非 HTTP 透传。6 条独立 HTTP 入口无多报。
- `python3 scripts/check-async-probes.py --output <新目录> --requests 1000` 使用 Node.js 22.15.0、Python 3.9.6、FastAPI 0.128.8、Uvicorn 0.39.0、HTTPX 0.28.1，本地回环测试接收器。16 并发共 1,000 条 Fetch → ASGI → HTTPX 与线程池 urllib 双出口，每条逐一匹配 5 个节点及两个下游实收的父 ID。另发一条真实 500 和一次取消，共收到 2,003 份报文、5,005 个节点。流式响应、原请求头、异常栈及测试敏感值排除通过。
- 临时 `python3 https.py tls2` 使用隔离双租户 Rust HTTPS 收集端、真实探针和 Java 演示服务。Fetch → FastAPI → Java 订单 → Java 库存 `5bf501cdfdf49362d641d07449aecc8e` 共 10 个节点。Fetch → FastAPI `1962bb0fea360a89d9deb0123620726d` 共 3 个节点，均记录 500，含 Python 失败函数栈。另一租户查询均为 404。原 Node、Python 演示分别为 `537c3ca134469779879a3649f1ed1e00` 与 `42a80369127d44f7b00f4ce2ceb5eb71`，各 8 节点。时间顺序、服务归属、EXIT 父子、JDBC、M1、四进程、JVM 指标与慢请求通过。Java 真实 500 的 Trace ID `159afa0724c09c460b5a8bfa48975ff6`、Span ID `19a5905589633c48` 与异常堆栈、访问日志及应用 ERROR 相符。
- 重跑标准 HTTP 的 `python3 scripts/check-polyglot-buffer.py --output <新目录>` 和 `--unsampled`。128 KiB 限额，16 并发，503 至少 30 秒。Node、Python 各成功 1 万次业务请求。业务 P95 2.402、2.999 ms，进程 RSS 峰值 60.22、20.73 MiB，导出峰值 114675、113673 字节，恢复后 0.23、0.65 秒确认队列归零。容量丢弃 10028、9975，发送丢弃 27、25，均含指标等遥测。零采样时慢请求与错误保留。上述性能数据仅适用于标准 HTTP 夹具。
- 双租户长测 PID 35923 和 35943 仍在运行。2793 秒时每租户 275 次状态检查无失败，业务响应均为 200，队列峰值各 2、当前均为 0，无写入失败、拒绝或回滚。尚未换证。未验证真实 Gunicorn 预加载多进程、HTTPX 自定义代理或直调 Undici。仍需另测 Java 业务 P99 和全天压测收尾。

### 4.49 Java HTTP 热点和尾延迟诊断

2026-12-13。实现、离线构建、链路回归通过。M5 的标准 P99 仍未通过。测试使用 `mini-apm/logs/tail.WLjH8E/`，保留 7072 及 24 小时长测。未变更采样率、存储或压测验收阈值。

- `scripts/LoadGen.java` 和 `scripts/check-agent-overhead.py` 在 `--diagnostics` 下记录正式请求的单调时间区间，计时结束后才写文件。按同机 HotSpot 的 `timenanos` GC 暂停区间计算订单、库存与负载进程各自的重叠次数及去重并集。临时 `python3 test_timeline.py` 核对边界相接、嵌套、跨进程去重，并重算 timeBefore、timeAfter 的 24 段共 24 万条记录，P99 与原输出一致。GC 日志反映时间重叠，不能证明因果。
- 旧包运行 `python3 scripts/check-agent-overhead.py --diagnostics --output <新目录>`，reference 为原脚本，P99 增幅 72.05%。临时 `bash flight old` 在两台订单 JVM 启动 JFR，`jfr print --events jdk.ObjectAllocationSample,jdk.ExecutionSample --stack-depth 28`。按 HTTP 工作线程上的第一个探针栈帧统计，Reflect.call 在探针帧中最常见，47 个执行样本。JFR 加载本身有开销，该轮不作验收。
- `trace/Tracer.java` 与 `trace/ServletAccess.java` 按实际 Servlet 请求类缓存方法句柄，直接调用 JDK HTTP 客户端，保留属性访问失败时的降级。新增 `scripts/fixtures/TraceHttpCost.java` 并扩展 `ReflectReloadCheck.java`。同步设计、工程 README 与[诊断口径](production-ingest.md#验证链路采样和业务开销)。
- 按 4.44 重新运行离线构建、SelfTest、ExportBufferCheck、ExportBatchCheck、TraceAllocationCheck 和 ReflectReloadCheck。64 个隔离加载器全部回收，父 ID、属性写失败和 500 正确。每请求 1 次和 1 万次 JDBC 的分配分别为 760、51464 字节。使用 `javac --release 17` 编译 TraceHttpCost，以 `java -Xmx64m` 分别加载旧包和新包，按旧、新、新、旧重复两次。模拟未采样请求 CPU 时间中位数 408.5 → 328.5 ns，分配 1480 → 1344 字节。该测试不含网络和真实业务。
- timeBefore、timeAfter 分别为新增诊断后旧包与新包的同机实测，负载同 4.44。无 / 有探针两组各 6 万次正式请求中，最慢的 600 次与任一 JVM 暂停重叠次数分别为 340 / 418、409 / 476。两轮 P99 增幅 136.42%、-7.27%。诊断关闭后独立启动三轮如下，各轮 5 次 500 与 3 次慢请求都保留，队列排空，正常导出无丢弃。

| 目录 | 普通保留 / 200 | 无 / 有探针 P95 ms | 无 / 有探针 P99 ms | P99 增幅 |
|---|---:|---:|---:|---:|
| run1 | 24 | 1.391 / 1.318 | 3.0805 / 3.9085 | 26.88% |
| run2 | 26 | 1.229 / 1.6655 | 2.6205 / 5.153 | 96.64% |
| run3 | 16 | 1.7725 / 2.1495 | 4.4405 / 5.636 | 26.92% |

- 临时 `python3 long.py --diagnostics --output <新目录>` 将同一对 JVM 的 ABBA 序列从 3 次延长到 9 次。各自 18 段 P99 中位数 2.158 / 2.230 ms，增幅 3.34%，按每 6 段分组分别为 74.05%、0.09%、-18.54%。不能用延长后的结果代替标准门槛。下一步在独立负载机上分离 CPU 竞争与预热影响。
- 临时 `python3 https.py tls` 在独立 HTTPS Rust 实例核对原 Node 和 Python 链路分别为 `32b6f9f70b5818ac67f0640d3ff6181a`、`e31ba4b8c2ce469a945adcdb82750356`，各 8 个节点。JDBC、父子、时间顺序、M1、进程和 JVM 指标、慢请求、租户隔离通过。Fetch 经 FastAPI 到订单和库存共 10 个节点。Java 500 的 Trace ID `795a20e87bf6ab3c2495225c3ed8570a`、Span ID `f0318d1dba3fd27b` 与堆栈、访问日志、应用 ERROR 一致。`git diff --check` 通过。

### 4.50 Java 请求体出口与实际父 ID

2026-12-13。设计、实现、离线构建、真实 HTTP 和 HTTPS 上报通过。使用 4.49 的隔离输出目录。未修改现有 7072 或运行中的长测。

- 新增 `scripts/check-http-write.py` 和 `scripts/fixtures/HttpWriteClient.java`。使用已有 OTLP 虚拟环境执行 `python scripts/check-http-write.py --binary collector-rust/target/release/mini-apm-collector --output <新目录>`。4.49 构建在 beforePost 复现固定长度 POST 下游返回 missing，调用方根下有两个出口。原代码只增强了读取输入流，连接建立后注入已经太晚。
- 在 `instrument/Pointcuts.java`、`AgentBridge.java`、`trace/Tracer.java` 让 `getOutputStream` 与 `getInputStream` 共用 `pointcut.http-client`。输出前注入，等待业务读取时恢复同一出口，写入期间不占用当前节点。按本地请求记录连接弱引用，未读取响应时在入口结束时标为不完整，不主动触发读取。已记录的同连接多次取流只产生一次出口。超限不保留连接表条目，仅记最后一个跳过的连接以避免连续重复计数。同步设计、README 和接入说明。
- 首版 firstPost 9 项通过，扩充后 post2 共 11 项通过。真实 Spring Boot 发送、接收并核对正文及父 ID，覆盖固定长度、分块、隐式 POST、缓冲、PUT、下游 500、两连接交错、GET 多次读取、未读响应、禁止输出异常及节点超限。正常固定长度 `5c3c1187ce3b5e3352e93883b63f7dc8`、下游 500 `8a855ea11a1cbaa56657804e59484ea6` 各 3 个节点。回环业务使用 HTTP，探针上报使用独立双租户 HTTPS。urllib3 提示本机 LibreSSL 版本警告，TLS 校验与查询成功。
- 重跑 4.49 的构建、自测、64 个加载器释放、缓冲、重试、合批和分配检查。最终版本 TraceHttpCost 对比本轮最初版本，模拟 CPU 中位数 410.5 → 328.5 ns，分配 1480 → 1392 字节。相对 4.49 增加了连接跟踪成本。单 SQL / 万 SQL 的分配为 776 / 51480 字节。
- 临时 `python3 https.py tlsPost` 再验 Node 和 Python → Java 订单 → 库存分别为 `f9dd27a918cdd3aa7c6550f30750aa6a`、`b83bdabb85944e30b498b834b1b007ec`，均为 8 个节点。Fetch 经过 FastAPI 共 10 个节点。M1、进程与 JVM 指标、JDBC、父子关系、时间、慢请求及隔离通过。Java 真实 500 `6195de19023f0c5c89402c2bd9999549` 的 `da74325a34dc0733` 关联堆栈、访问日志和应用 ERROR。
- 再跑 `python3 scripts/check-agent-overhead.py --output <新目录>`，postRun 普通保留 24/200，错误 5/5，慢 3/3，导出无丢弃。无 / 有探针 P95 为 1.549 / 1.997 ms，P99 为 3.5535 / 4.0585 ms，增幅 14.21%，仍未达标。GC 后订单堆为 16971 / 17401 KiB。尚未覆盖 JDK HttpClient、跨线程读写、显式提前 connect 和流内部 write 异常。
- 03:32 检查长测 PID 35923、35943 均存活，8049 秒时默认租户上报有 2 次 599、两路查询各 1 次 599。脚本将 OSError 和 HTTPException 合并计为 599，无法由此判断具体异常或是否落库。各租户 792 次轻量状态成功、无失败，队列无写失败、拒绝或回滚。此轮无法通过全程无中断验收。只读扫描已有审计中 default 的 /api/traces，02:39:09.721 前出现 11.33 秒完成时间间隔。不能据此确认根因。原任务继续运行，仍需核对换证窗口与最终计数。

### 4.51 区分长测通信异常、写入回执和实际计数

2026-12-13。设计、脚本及隔离换证测试完成。输出在 `mini-apm/logs/tail.WLjH8E/`。现有 24 小时进程仍使用启动时加载的旧版脚本，未中止、未热改、未向其库写测试数据。

- 旧长测 03:37 仍在运行，8342 秒时默认租户保持连接查询、新连接查询分别 1 次 599，上报 2 次 599。两租户各 821 次轻量状态检查成功。队列峰值各 2，写失败、拒绝、回滚均 0。收集端 RSS 采样峰值 823.75 MiB。缺少原始异常具体类别，当前无法归因。
- 用临时 `python3 gaps.py` 扫描已有审计，再用 `python3 window.py` 通过 HTTPS 只读查询 02:38:47 至 02:39:19 两个租户的 bench-orders 链路。各 252 条。默认租户两个写入分片都在 02:38:58.428 至 02:39:08.431 之间出现约 10 秒的请求起点间隔，序号分别为 57318 → 57320、57303 → 57305，按步长 2 未跳号。审计完成时间与请求起点为不同口径。
- 03:37:19 临时 `python3 reconcile.py` 通过受信任的回环 TLS 读取默认租户。全量计数前后两次读取最新链路，最新偶数序号 99134、奇数序号 99119 均未变化，由此计算模拟链路 99127 条。加 2 条预检后应为 99129 条、793032 个节点，查询结果一致。仅为该时点的计数，不能排除后续缺失，也不意味着客户端无中断。原脚本最终以 200 回执加 2 严格断言，若存在已提交但未收到确认的请求，可能在收尾 500 前因计数差异退出。到期须核实旧任务进程、回执和 real-500.log，缺失时单独核对两个租户及执行末次 500。
- `scripts/benchmark-rotation-soak.py` 增加有界的 `request-errors.jsonl` 和每流最近错误，记录耗时、异常类型、时间、写入序号及是否接近换证。不记录令牌、正文、URL 和异常消息。对两个租户分别计算实际条数减确认条数的差值。计数不等时继续收尾，`countsPassed` 和 `loadPassed` 必须为 false。更新设计 11.15 和[验收说明](production-ingest.md#上报查询与管理鉴权)。
- `python3 -m py_compile scripts/{benchmark-rotation-soak,check-rotation-errors}.py`、`git diff --check` 通过。以下均使用独立本机 CA、内嵌 Rust 收集端、`--openssl /opt/homebrew/opt/openssl@3/bin/openssl`。新建 `python3 scripts/check-rotation-errors.py --binary collector-rust/target/release/mini-apm-collector --output <新目录>`。16 秒内在第 8 秒换证，实际写入后注入一次客户端 TimeoutError，查询收到响应后注入一次 ConnectionResetError。两个租户都留下最终计数，差异为一条链路、8 个节点，测试按预期判负且收尾夹具执行。此夹具只验证回调执行，不代替真实 500。另注入 200 次错误，保留 16 行样本，计数和最后一个序号正确。
- `python3 scripts/benchmark-rotation-soak.py --seconds 16 --rotate-after 8 --sample-seconds 1 --binary <同上> --output <新目录>` 健康对照两租户各 194 条、1552 个节点，两类日志各 50 条，计数差均为零，负载及状态均通过。临时 `python3 fault.py <二进制> <新目录>` 注入一次状态超时，18 秒完成换证，两租户计数一致，状态判负，负载判通过，整体判负。

### 4.52 隔离本地审计写入并定位收集端超时

2026-12-13。设计与代码完成，Rust 离线构建、单测、内嵌库和双租户本机 HTTPS 回归通过。结果在 `mini-apm/logs/stall.oXozsh/`。未替换 7072、61322 或原长测脚本进程。没有更改存储格式或探针协议。

- Rust `audit.rs` 改用一个专用写线程和 128 个有界排队位置，沿用原 128 个审计请求席位。只在收到文件写入确认后响应，保留管理与登录同步落盘。写盘失败时停止并拒绝待确认和后续审计。测试模拟磁盘阻塞、仅剩一个 Tokio 阻塞线程、客户端取消、队列饱和和文件写入失败。独立线程减少对阻塞线程池的占用，租户之间仍共享审计文件。
- 新增 `timing.rs`，在 `auth.rs`、`db.rs`、`ingest.rs`、`main.rs`、`writer.rs` 按租户记录写行、提交、查询和审计的等待与执行时间。状态接口增加 `storageTiming`、`committedWithoutReceiver`。单测覆盖回退重试的阶段次数和同批两个请求中仅一个内部接收端断开。双租户及换证脚本保留诊断快照。同步设计 11.14、工程 README 及[统计口径](production-ingest.md#分阶段定位超时)。
- 使用本机 DuckDB 2.0.1 动态库。在 `collector-rust` 执行 `cargo fmt --check`、`cargo clippy --release --locked --offline --all-targets --no-deps -- -D warnings`、`cargo test --release --locked --offline`、`cargo build --release --locked --offline`，36 项测试通过。主工程执行 `python3 -m py_compile scripts/{benchmark-tenants,benchmark-rotation-soak,check-rotation-errors}.py` 和 `git diff --check` 通过。
- `python3 scripts/benchmark-tenants.py --binary <改动前快照或本次 release> --output <新目录> --seconds 20 --writers 16 --readers 4`，按旧、新、新、旧顺序各跑一轮。链路每秒 366.03、477.99、521.03、566.51，链路 P95 依次 71.95、29.97、26.46、19.64 ms，查询 P95 77.74、33.13、15.05、8.91 ms，采样 RSS 峰值 297.31、306.5、328.5、349.95 MiB。各轮隔离与审计通过，队列峰值各 8，错误、拒绝、回滚均 0。结果随执行顺序变化，不能据此认定稳定提速或内存下降。
- `python3 scripts/benchmark-quack.py --backend embedded --collector-bin collector-rust/target/release/mini-apm-collector --requests 10000 --workers 16` 实测 884.15 条/秒，写入与混合查询 P95 为 19.68、8.76 ms，RSS 峰值 156.45 MiB。强制重启和重试去重后 10001 条链路、80008 个节点，重复发送一条 1200 节点的大请求后 10002 条、81208 个节点。未找到原临时 Quack 扩展，本轮未复测远程后端。
- `java -cp 'collector/target/collector.jar:collector/target/lib/*' mini.apm.collector.storage.JsonlMigrator "$PWD/data" <新库>` 连跑两遍。进程、链路、指标、事件首次分别导入 46、105、18547、46，失败 0。第二次全部跳过。四个原件 `shasum -a 256 -c` 通过。
- `python3 scripts/check-rotation-errors.py --binary <release> --output <新目录> --openssl /opt/homebrew/opt/openssl@3/bin/openssl` 通过。16 秒本机换证测试在已收到 200 后模拟丢失一次写入回执和一次查询响应。按预期判负，差额为 1 条链路、8 个节点。两个租户六阶段均有数据，内部接收端丢失数为 0，符合故障注入时点。
- `python3 scripts/benchmark-rotation-soak.py --binary <release> --output <新目录> --seconds 20 --rotate-after 10 --sample-seconds 1 --openssl /opt/homebrew/opt/openssl@3/bin/openssl` 最终短测两租户各 242 条、1936 个节点、两类日志各 62 条。新连接看到新证书，保持连接及新连接查询和上报均无错误，状态各 20 次成功，队列峰值各 1，RSS 峰值 272.44 MiB。另跑 24 秒第 12 秒换证对照，同样通过。
- 临时回环脚本 `python3 -u https.py tls-final` 使用独立本机 CA、动态 HTTPS 端口、演示服务 8081–8084。Node 和 Python 分别调用两个 Java 服务，各 8 个节点，父子关系、服务归属、时间顺序、JDBC、探针隔离、进程与指标、慢请求通过。真实 Java 500 的 Trace ID `c0c8dd469c6181ac6879000227f43b5a`，Span ID `dc459c6489be5e91`。状态 500、IllegalStateException、请求日志与应用 ERROR 对齐。额外验证 Fetch → ASGI → Java 正常链 10 个节点和异常链 3 个节点。
- 03:51 只读核对 61322 的旧版长测，已运行 9153 秒。两个租户各 901 次状态采样成功，队列峰值各 2，拒绝、失败、回滚均 0，RSS 峰值 823.75 MiB。默认租户仍有 2 次写入和 2 次查询通信异常。两个租户写入执行峰值 11.250 秒和 9.163 秒，排队峰值 0.348 秒和 0.203 秒。历史峰值无时间戳，无法证明与通信异常同时发生。原任务无法满足零中断要求，继续保留至换证和收尾以核对计数及真实 500。下一步在新版本持续负载中对照慢阶段和异常时刻，复测 Quack。

### 4.53 合并等待中的链路与指标查询，限制大响应并发

2026-12-13。设计、代码、离线构建和本机端到端测试完成。证据目录为 `mini-apm/logs/list.R9Jxuy/`。未重启旧版 7072 或 61322，没有变更数据库格式和探针协议。

- 新增 `collector-rust/src/read_queue.rs`，通过 `main.rs` 接入链路列表和普通指标快照。只合并同租户、同接口、所有参数值相等且尚未开始查库的请求。每个请求单独鉴权、准入、返回和审计。首个请求断开时其他请求可继续。开始 SQL 前关闭该组，保证后续新请求可以读到新提交。每个租户对这两个接口共用 4 个大响应发送席位。同步设计 11.6、工程 README、[压测与计数说明](production-ingest.md#大数据量查询压测)及 `benchmark-tenants.py` 的状态快照。
- `collector-rust` 下使用本机 DuckDB 2.0.1 执行 `cargo fmt --check`、`cargo clippy --release --locked --offline --all-targets --no-deps -- -D warnings`、`cargo test --release --locked --offline`、`cargo build --release --locked --offline`。42 项单测通过，覆盖参数与游标、断开、失败重试、席位随响应释放及 HTTP 版本差异。主工程 `python3 -m py_compile scripts/{benchmark-query-load,benchmark-tenants,check-trace-batch}.py` 和 `git diff --check` 通过。
- 初版只合并列表时 32 并发混合查询由 117.46 到 245.97 请求/秒，但 RSS 采样峰值由 341.52 升至 428.88 MiB。合并指标后一次并发大响应测试出现 IncompleteRead，预期 13,538,949 字节，仅收到 6,296,830。保留 `new2.log`。临时 `python3 wide.py <二进制> <夹具> <输出> 10` 每轮用 32 个客户端读 64 次全天指标，逐次核对 SHA-256。加入发送席位前后各 640 次均完整，`netstat -m` 的全机网络内存分配拒绝累计增量分别为 79,712 和 0。原截断未能稳定复现，全机数据不证明单次故障原因。
- `python3 scripts/benchmark-query-load.py --binary <快照> --fixture logs/query-ab.Ss7768/fixture.duckdb --output <新目录> --clients 32 --repeats 200 --wide-clients 32 --wide-requests 64 --reference <基线>/result.json`。15 万条链路、120 万个节点，单租户本机 HTTP，持续写入事件，每轮 600 次混合读和 64 次全天指标读。基线使用本轮修改前二进制。8 轮共用同一份只读夹具副本来源，11 类响应摘要一致，写失败和最终积压均为 0。以下压测在仅涉及鉴权提前拒绝的连接修正前完成。
- 固定条件按旧、新、新、旧顺序测试。旧版混合吞吐 172.90、171.16 请求/秒，列表 P95 220.88、250.86 ms，全天指标 P95 1729.26、1800.49 ms，采样 RSS 峰值 672.39、685.17 MiB。新版分别为 691.93、628.19 请求/秒，60.49、74.79 ms，291.48、366.94 ms，523.72、518.00 MiB。每轮 200 次列表请求实际执行 21 次，264 次指标请求执行 27、28 次，大响应等待 49、52 次，超时 0。新旧用时不同，事件写入量也不同。
- 新增 `--distinct-windows`，每次列表或指标请求使用不同时间上界，所有返回字节仍相同。再按旧、新、新、旧顺序测试，实际合并 0 次。旧版混合吞吐 182.84、160.80，新版 170.76、156.68 请求/秒，分别低 6.6% 和 2.6%。列表 P95 从 195.87、228.02 升至 213.76、286.72 ms，全天指标 P95 从 1661.55、1700.70 变为 1640.94、1703.02 ms。独立时间窗未见提速，仍需优化。
- 从 DuckDB 官方扩展目录取得 v2.0.1/osx_arm64 的 httpfs 与 quack 签名扩展，未关闭签名校验。执行 `python3 scripts/benchmark-quack.py --backend <embedded|quack> --collector-bin collector-rust/target/release/mini-apm-collector --requests 10000 --workers 16`，远端另加 `--extensions <输出目录>/ext`。两轮独立测试的内嵌与 Quack 吞吐为 787.04、225.93 条/秒，写 P95 为 24.09、81.02 ms，混合查询 P95 为 14.62、9.00 ms。内嵌 RSS 峰值 172.06 MiB。Quack 收集端 97.20 MiB、存储 266.66 MiB、同一时点总峰值 337.73 MiB。内嵌强制重启和 Quack 停库 503、同一收集端各重建一次读写会话、重试去重与冲突回滚均通过。两组最终 10002 条、81208 节点。回环测试，未验证跨主机断网。
- `python3 scripts/check-trace-batch.py --binary <release> --output <新目录>` 通过。新增两租户同参数的 128 次并发读，分别验证 67 条与空链路列表、同服务不同指标值、每次独立请求 ID 与审计租户、路由和状态。最终一轮实际执行 31 次，共享 97 次。原批上报、重复写、冲突回滚及重试通过。
- OTLP 虚拟环境运行 `python scripts/check-otlp.py --binary <release> --output <新目录> --otlp-port <临时端口>` 验证真实 HTTP 500、堆栈和两类日志。临时 `python metrics.py <release> <新目录>` 执行 `check-otlp-metrics.py` 的 `wire_checks`。前 8 次有 3 次在 401 后复用连接发送下一次请求时出现 BrokenPipe。修改 `auth.rs` 对仍有未读请求体的 HTTP/1 鉴权提前拒绝显式关闭连接，保留原告知状态和 HTTP/2 行为。未修改 wire_checks，连续 12 次通过，含鉴权、解压限额、重传后 3 个有效指标点、直方图、纳秒精度和租户隔离。环境仍有 urllib3 LibreSSL 提示。未定位到官方 Java Agent JAR，本轮未重跑该脚本的官方 JVM Agent 部分。
- 最终 release 用 `python3 scripts/benchmark-rotation-soak.py --binary <release> --output <新目录> --seconds 32 --rotate-after 16 --sample-seconds 1 --rate-per-tenant 40 --openssl /opt/homebrew/opt/openssl@3/bin/openssl` 通过。双租户各 31 次状态采样成功，链路分别 1207、1205，两类日志各 303 条。回执与计数相等，换证前后无通信异常，队列峰值各 2，RSS 采样峰值 253.80 MiB。临时回环脚本 `python3 -u https.py tls-verified` 检查 Node、Python 分别经订单调用库存各 8 个 Span，父子关系、时序、JDBC、进程、指标、隔离和慢请求均通过。真实 Java 500 的 Trace ID `082b1213379629e02c85b0ff7eca8b89`、Span ID `7bd7b944d06421fc` 与请求日志、应用 ERROR、异常堆栈一致。Fetch → ASGI → Java 正常和异常链分别 10、3 个节点。
- 04:09 核对原 24 小时长测进程仍运行，已过 10256 秒。两租户各 1010 次状态采样成功，队列峰值各 2，写失败、拒绝及回滚 0，采样 RSS 峰值 823.75 MiB。默认租户仍有 2 次写入和 2 次查询通信异常，不能通过零中断验收。下一步排查不同时间窗下的高并发开销，跟踪原长测的换证及最终计数与真实 500，持续负载下复核新版本的大响应发送限制。

### 4.54 滑动时间窗查询、离线部署与长测中断核验

2026-12-13。查询优化的设计、代码、离线构建、本机回归完成。双租户 24 小时验收重新开始，未到换证时间。证据位于 `mini-apm/logs/window.avwXtX/`，下文称为 `$p`。数据库格式、探针协议和界面保持不变。

- `collector-rust/src/queries.rs` 在候选查询内复用必要的 Span 列，按 Trace ID 确定根、服务数和实际错误状态。仅当候选已满且有效根不足以判定下一页时回退。补测候选全是子片段、相同时间戳、尾页、空结果、跨时间窗节点和同服务多实例。`main.rs`、`read_queue.rs`、`timing.rs` 分开统计等待、取数和编码。同步设计 11.6、主工程 README 和 [压测说明](production-ingest.md#大数据量查询压测)。
- 本机重启后原临时目录中的动态库不可用。复用本机构建缓存，确认 DuckDB v2.0.1。执行 `DUCKDB_LIB_DIR="$p/offline" bash scripts/package-rust.sh "$p/release"`，将输出目录移至 `$p/portable`，用 `otool -l` 检查相对加载路径，移动后的 macOS arm64 包通过实际启动与压测。Linux 分支未实测。设置 DUCKDB_LIB_DIR 和 DYLD_LIBRARY_PATH 后在 collector-rust 运行 `cargo fmt --check`、`cargo clippy --release --locked --offline --all-targets --no-deps -- -D warnings`、`cargo test --release --locked --offline`、`cargo build --release --locked --offline`。新测试初次格式检查有差异，rustfmt 后全部通过，43 项单测通过。
- `python3 scripts/benchmark-query-load.py --binary <版本> --fixture logs/query-ab.Ss7768/fixture.duckdb --output <新目录> --clients 32 --repeats 200 --wide-clients 32 --wide-requests 64 --sliding-windows --reference "$p/sliding-base/result.json"`。复制本轮源码，仅用 HEAD 的 TraceQuery 查询和翻页实现构建对照，依次运行 old1、new1、new2、old2。15 万条链路、120 万个 Span、207360 个指标点，每轮 600 次混合查询和 64 次全天指标查询，持续写入事件。11 个预热摘要和 664 个计时摘要逐项一致，查询合并为 0，写队列峰值 1，最终积压、写失败和大响应超时均为 0。
- 旧版两轮混合吞吐 186.65、170.72 请求/秒，新版 219.01、218.65。链路列表 P95 从 184.99、214.47 ms 降至 156.77、153.79 ms。列表平均等待从 155.55、170.03 ms 降至 132.32、132.43 ms，平均取数从 17.77、19.54 ms 降至 12.74、12.78 ms。全天指标 P95 旧版 1520.88、1662.65 ms，新版 1545.49、1570.92 ms。RSS 采样峰值旧版 593.70、667.84 MiB，新版 599.80、659.48 MiB。后二项未见稳定改善。此前尝试提前释放读连接时，采样峰值从 614.91 升至 718.56 MiB，全天指标 P95 从 1617 升至 1869 ms，未保留该方案。新增报告模式字段后以 4 并发分别回归固定条件、独立上界、滑动时间窗。
- 旧长测 `logs/writes.TWyorG/soak-24h` 最后快照 15503 秒，两租户各 1526 次状态成功，默认租户写入、查询各 2 次通信异常。主机 09:19 启动后原压测进程和收集端已消失，未取得换证及最终回执，中断原因未定。用临时只读 JDBC 程序 `java -cp 'collector/target/lib/*' "$p/work/Reconcile.java" <默认库> <租户 B 库>` 核对两库分别 184086、184158 条链路，每条 8 个 Span，各写入分片内部连续。请求日志与应用 ERROR 各 46022、46041 条，按两个 ID 双向关联无缺项。读前读后 SHA-256 一致。无法据此确认所有提交都收到了回执。
- 对 7072 两个数据库离线备份，逐字节比较并记录 SHA-256。通过 `$p/live/start.sh` 和 `python3 "$p/live/demo-start.py"` 恢复 HTTPS 7072、OTLP 4318、两个订单服务 18085 和 18086 及其日志采集。初次等待 2 秒时连接尚未就绪，实际监听后未鉴权查询返回 401。`python3 "$p/live/final-500.py"` 核对两条真实 500，默认租户 `9bbfb0abe0a0b609e598f5c5f62a9372` / `fba38f3b1ade8245`，租户 B `35f392ac75815c2aa2128dec7953f0af` / `8735abb7a032a148`。客户端、Span、请求日志均为 500，堆栈、应用 ERROR 和独立审计匹配。互查返回 404 且关联日志为空。
- `python3 -u "$p/work/poly.py"` 通过，Node 和 Python 经订单到库存的链路分别为 `3eb9e797f5ead9501b963d331a7ff9b6`、`a814b5d6db434953b2ed191ce62806bd`，各 8 个 Span。父子、时序、JDBC、类加载隔离、四服务进程、JVM 指标和慢请求 811909 微秒均通过。临时 8081–8084 服务已退出。`python3 scripts/check-trace-batch.py --binary "$p/portable/mini-apm-collector" --output "$p/check-batch"` 通过批量、重试、回滚、恢复及双租户并发查询和独立审计。
- `python3 scripts/benchmark-rotation-soak.py --binary "$p/portable/mini-apm-collector" --output "$p/short" --seconds 32 --rotate-after 16 --sample-seconds 1 --rate-per-tenant 40 --openssl /opt/homebrew/opt/openssl@3/bin/openssl` 通过。换证前后十路请求全部成功，两租户分别 1143、1145 条链路，日志各 287 对，计数差 0，各 31 次状态采样成功，队列峰值 2，采样 RSS 峰值 308.48 MiB。
- 新增 `python3 scripts/inspect-rotation-soak.py <目录>`。只读核验旧长测为 interrupted，短测为 passed，新长测为 pending。`python3 scripts/check-rotation-errors.py --binary "$p/portable/mini-apm-collector" --output "$p/status-verify" --openssl /opt/homebrew/opt/openssl@3/bin/openssl` 验证过期进度、进程中断、缺失收尾、丢回执、查询重置、计数差异及失败回执。脚本语法检查和 `git diff --check` 通过。
- 09:41:47 用同一版收集端启动新长测，参数改为 `--output "$p/soak-24h" --seconds 86400 --rotate-after 43200 --sample-seconds 10 --rate-per-tenant 12 --completion-script "$p/finish/final-500.py"`。独立回环 61085，PID 20019、20039。前 101 秒两租户各 1170 次链路写入成功，无通信异常，队列峰值各 2。下一步核对 12 月 13 日 21:41:47 的换证、12 月 14 日 09:41:47 以后的完整回执与 7072 真实 500，继续排查全天指标响应开销。本地 CA 与独立端口的测试不能证明生产证书或外部审计归档验收通过。

### 4.55 中英文首页与源码发布前验证

2026-12-13。更新仓库首页和英文 README，使用隔离演示的跨语言时间轴与 Java 500 堆栈截图，说明默认内嵌 DuckDB、Java 本地演示、Rust HTTPS 试点及 OTLP/HTTP 的适用范围。截图使用示例主机名。压测数字引用 4.54 的两轮本机测试。同步路线图中的日志关联现状。此阶段没有改变运行时设计。

- 使用 `git checkout-index --all --prefix=<临时目录>/` 从暂存文件导出干净的构建输入。首次使用本机 Maven 默认仓库失败，改用 `MAVEN_OPTS="-Dmaven.repo.local=$HOME/.m2/repository" bash scripts/build.sh` 后离线构建通过，依赖仍要求预先缓存。Java SelfTest、`cargo fmt --check`、`cargo test --release --offline --locked`（43 项）、Python 编译及 Bash、Node.js 语法检查通过。
- 在导出目录运行 `bash scripts/start-all.sh`。首次启动会话结束后演示进程退出，独立会话重启通过。`curl -i 'http://127.0.0.1:8081/api/orders/1?fail=true'` 返回 500，Span 与异常栈中的 IllegalStateException 符合预期。8083 的 /api/node 和 8084 的 /api/py 分别经订单和库存服务，各 8 个 Span，父子、时序和 JDBC 归属通过。Playwright 检查中英文详情和窄屏链路列表。核对 PID 后用 `bash scripts/stop-all.sh` 关闭本轮五个演示进程。7072 和独立长测未重启。
- 临时脚本校验 README 的本地文件、章节链接和图片，`git diff --cached --check` 及新增文本敏感信息检查通过。发布前 GitHub 流量接口汇总为 0 次页面浏览、22 次克隆、16 个独立克隆来源。后续需要另行核对访问与使用情况，克隆数不能代表用户数。

### 4.56 GitHub 首页默认英文

2026-12-13。根目录 `README.md` 展示英文正文和英文演示截图，顶部「简体中文」链接到 `README.zh-CN.md`，中文页可通过「English」返回。原 `README.en.md` 保留为旧链接入口。仅调整文档，未改变控制台、登录页及浏览器语言偏好。

- 用 Python 检查三份 README 的相对链接、图片、章节锚点及双向语言导航，执行 `git diff --cached --check`。发布后需核对 GitHub 实际渲染的默认语言和切换链接。

### 4.57 日志易架构对照与反向检索验证

2026-12-13。以 `c1363b0` 为基准，核对用户提供的架构图、日志易公开白皮书、Rust 接口与数据表、采集配置和既有验收证据。新增[日志易 29 项对照](rizhiyi-comparison.md)，从[商业路线图](commercial-roadmap.md#日志易架构对照)链接。此阶段为对标分析，未更改产品、运行时设计或部署，未做竞品同机性能测试。

- 使用临时 `python3` 脚本通过本地 CA 和两个租户各自的只读凭据访问 HTTPS 7072。复查 4.54 两条历史 500，详情、请求日志、应用 ERROR 和异常堆栈匹配。用 `GET /api/traces?q=Order%20processing%20failed` 搜索已确认存在的错误正文，两个租户均返回 0 条。核对 `queries.rs` 后确认现有 q 仅匹配根名称或完整 Trace ID。
- 用 Python Counter 与 MarkdownIt 验证 29 项分类合计、6 张表格和 13 处本地引用，执行 `git diff --check`。建议优先实现脱敏后日志反查、关联歧义处理及独立容量验收。检索、业务流水号串联和新增权限均为待实施项。

### 4.58 日志中心一期与百万条并发查询验收

2026-12-13。设计见 11.7.10，接口与[基准复测说明](production-ingest.md#日志中心)已同步。Rust Collector 新增只读 `POST /api/logs/search`、独立限流和 `logSearchAdmission`，查询原有两张日志表，未增加写入、迁移或索引。共用控制台为 7072 增加中英文日志中心、筛选、游标分页、返回原搜索与节点关联日志。保留 Java 版原入口。单次最多 24 小时，支持现有请求路径与脱敏应用 ERROR 检索。

- **构建和回归通过**。在 `mini-apm/` 使用离线 DuckDB 动态库，`p=$PWD/logs/center.GMP3Df`。在 `collector-rust/` 执行 `cargo fmt --check`、`cargo clippy --release --locked --offline --all-targets --no-deps -- -D warnings`、`cargo test --release --locked --offline`，45 项通过。回到主工程执行 `bash scripts/package-rust.sh "$p/final"`、`node --check "$p/main.js"`（提取内联脚本）、`python3 -m py_compile scripts/benchmark-log-search.py`、`python3 scripts/check-trace-batch.py --binary "$p/final/mini-apm-collector" --output "$p/regression"`。TLS、角色隔离、64 条链路、重复重试、回滚恢复与审计回归通过。
- **部署与实测通过**。确认两租户写队列为空，停止旧 7072 进程。旧进程退出超过首次等待时限，服务有短暂中断。确认退出后离线备份两库，用原配置启动新版 7072 和 4318，独立 61085 长测进程未重启。运行本机临时脚本 `python3 "$p/final/final-500.py"` 和 `python3 "$p/prove.py"`。18085、18086 各请求一次 `GET /api/orders/1?fail=true`。只输入 `Order processing failed for order 1`，默认租户命中 `93fb07500bf928c523934679f347b0ce` / `9e630a1873b68804`，tenant-b 命中 `2778d6b2367b4a9a1b8ca48ced943562` / `56670168e555bd4e`。客户端、入口节点、请求日志均为 500，堆栈有 ServletException 与 IllegalStateException。两组 ID 各查回请求日志与应用 ERROR 各一条，另一租户查回 0 条且链路 404。6 次搜索均有审计，未含检索正文。
- **真实浏览器通过**。`python3 "$p/live-browser.py"` 用 Chromium 在 7072 登录，从正文进入错误页签再返回搜索和查看关联日志。另用 `python3 "$p/preview.py" final ui6` 与 `python3 "$p/ui-last.py" ui6` 验证中文 1440×900、英文 390×844，覆盖脱敏、前后页、空结果、模拟 503 和重试。早期预览曾遇到启动未就绪和浏览器关闭时的异步等待警告，调整本地测试等待后复跑通过。`python3 "$p/java-test.py"` 用 Java Collector、临时库及最新 HTML 核对链路列表和总览，不显示日志中心、不请求新接口。
- **失败和修正**。扩容配置首轮 1,280 次查询成功，P95 447.22 ms。改用 7072 同配置后，旧共享读队列的 100 ms 等待限制使 480 次中有 308 次 503。为日志搜索增加独立等待区，保留共享读池配置、写入及原查询等待策略。相同配置复测 480/480 成功。
- **正式压测**。`java --class-path 'collector/target/lib/*' scripts/fixtures/LogSearchSeed.java "$p/fixture.duckdb" collector-rust/src/schema.sql` 生成 80 万请求、20 万应用 ERROR 和 80 万关联节点。`python3 scripts/benchmark-log-search.py --binary "$p/final/mini-apm-collector" --output "$p/accept" --fixture "$p/fixture.duckdb" --clients 32 --rounds 100` 在回环独立端口运行相同二进制和两租户预算。五种查询各 640 次，3,200/3,200 成功，70.23 次/秒，P50/P95/P99 为 446.46/550.41/608.82 ms，全部类型仅搜正文 P95 554.51 ms。每约 100 ms 采样 Collector 进程，RSS 峰值 331.23 MiB。3,198 次搜索排队，0 拒绝，结束积压 0。并行 162 次链路详情 P95 41.86 ms，655 条单条请求日志写入 P95 19.22 ms，写队列峰值 1、结束 0，无失败、拒绝或回滚。原始统计在本机 `$p/accept/result.json`。
- **边界与下一步**。这是预置合成数据的短时首页查询测试，仅一个租户承载压力。尚未覆盖深分页、服务和实例过滤的大表成本、双租户持续满载、Quack 后端及生产数据分布。下一步评估按服务授权、保存查询与通用日志源。独立证书轮换长测沿用原验收记录。

### 4.59 六级应用日志与千万条搜索

2026-12-13。用户澄清需要正常应用输出。4.58 的访问日志加 ERROR 仅作为旧协议回归。设计见 11.7.11，接入及压测命令见[日志中心](production-ingest.md#日志中心)。本轮代码、构建及本机内嵌库验收完成。

- **实现**。新增应用日志表、`POST /v1/application-logs`、文件采集器、OTLP 非 ERROR 和无关联日志映射。独立采集、写前脱敏、按事件 ID 去重、按时间清理。中英文页面默认打开应用日志，可查级别、来源和正文。原 ERROR 接口继续支持。添加最近一分钟优先检索、空结果范围、可选 UTC 每小时摘要、日志并发上限和离线按小时分区的 Parquet 导出及检索。
- **构建**。主工程执行 `MAVEN_OPTS="-Dmaven.repo.local=$HOME/.m2/repository" bash scripts/build.sh`、`java -cp 'agent-core/target/agent-core.jar:bridge/target/bridge.jar:dist/agent/lib/asm-9.7.1.jar' mini.apm.agent.selftest.SelfTest`。默认 Maven 仓库 /opt/repository 不可用，切到已有缓存后通过。Rust 目录执行 `cargo fmt --check`、`cargo clippy --release --locked --offline --all-targets --no-deps -- -D warnings`、`cargo test --release --locked --offline`，48 项通过。用本机 DuckDB 2.0.1 和 `bash scripts/package-rust.sh "$p/v5"` 打包。本轮 `p=$PWD/logs/log10.Oc79sV`，仅本机运行资料。
- **存储和协议**。运行 `python3 scripts/check-application-logs.py --binary "$p/v5/mini-apm-collector" --output "$p/reg5"`，覆盖 6 级、重放、同毫秒相同两行、无链路、秘密字段脱敏、迟到日志、租户隔离、OTLP JSON 部分拒绝和重启恢复。初版测试重复创建目标目录，已改用关闭后的文件副本复验。标准 Python SDK 本机缺少 opentelemetry 包，未重跑 SDK 全套。另在启用可选摘要前的 v4 上运行 `scripts/check-trace-batch.py` 通过。执行两次 `java -cp 'collector/target/classes:collector/target/lib/*' mini.apm.collector.storage.JsonlMigrator data "$p/migrated.duckdb"`，首次导入 processes 46、traces 105、metrics 18,547、events 46，第二次全部跳过，零失败。前后四个 JSONL 的 SHA-256 一致。
- **7072 实机**。确认写队列清空，分别在 v4 和 v5 切换时停旧进程并保留两租户离线副本。短暂中断后恢复 7072 和 4318，v5 本地启动脚本设 `MINI_LOG_HINT_HOURS=12`，项目默认仍关闭。独立 61085 长测未重启。本地临时 `python3 "$p/exercise.py"`、`python3 "$p/checklive.py"` 和 `python3 "$p/browser.py"` 核对重启前后数据及新请求。正常 200 的 Trace `43d4622e68c32e73c18ad9c634130fff`，INFO 搜索命中 3 条同节点应用日志和 1 条请求日志。慢请求 `fe9d8636c6d13f4fb5207b164a0714f2` 包含 WARN。500 的 `7a7b22fbcd2dabab6902f8cd7a56e367` 有 INFO、ERROR、HTTP 500 和 IllegalStateException。跨租户反查为空。Node 和 Python 经两层 Java 都有 8 个 Span，父子及时间顺序正确。Chromium 中文桌面 1440×900、英文移动 390×844 核对筛选、前后页、无链路、双向跳转、空结果、503 重试。复跑时旧列表也恰好 4 行，首次等待条件过早满足，随后改为核对新筛选和 HTTP 200 后通过。
- **调优过程**。最初的混合数据生成在用户澄清后停止，另生成独立的 1,000 万条应用日志库。使用同机临时对照构建禁用时间分段与空结果复用，128 次中 30 次 503，链路小样本 P95 达 4.30 秒。保留一条普通读连接并修正空区间复用后，3,200 次完整窗口 P95 564.75 ms，但 400 次无匹配检索有 399 次复用。更换每次无匹配的关键词，在 384 次完整窗口混合查询中，不开摘要 P95 5,072.89 ms，开启 12 小时位图后为 597.57 ms，均无拒绝。位图占 1.5 MiB。补充独立启动 RSS 采样后再做以下正式复测。
- **正式复测**。使用 `java -Xmx192m --class-path 'collector/target/lib/*' scripts/fixtures/ApplicationLogSeed.java "$p/apps.duckdb" collector-rust/src/schema.sql 10` 预置 INFO 690 万，TRACE、DEBUG、WARN 各 100 万，ERROR 10 万。含 200 万无链路日志、100 万关联 Span，访问日志 0。执行 `scripts/benchmark-log-search.py --application --hours 10 --window N --clients 32 --rounds 100 --hint-hours 12 --unique-misses`，独立 HTTPS 端口使用 v5 和 7072 同等预算。N 取 1、10，每组 3,200 次，八种条件各 400 次，无匹配词逐次变化。两组全部成功，空结果复用次数为零，写队列峰值 1、结束 0，无拒绝、失败或回滚。数据在 `$p/measured1/result.json`、`$p/measured10/result.json`。

| 时间窗口 | 查询/秒 | 搜索 P95 / P99 ms | 启动 / 负载 RSS 峰值 MiB | 链路 P95 空载 → 压测 ms | 并行 INFO 写入 P95 ms |
|---|---:|---:|---:|---:|---:|
| 1 h | 59.11 | 574.13 / 598.21 | 329.62 / 400.95 | 32.21 → 30.14（196 次） | 17.3（784 条） |
| 10 h | 59.3 | 606.93 / 639.5 | 330.27 / 402.33 | 33.69 → 30.03（195 次） | 17.09（783 条） |

- **冷存储**。打包完成前首次提前调用被系统终止，打包和签名完成后 `archive-logs "$p/apps.duckdb" "$p/archive" 1699999200000 1700038800000` 生成 11 个 UTC 小时分区，合计 10,000,000 行，440,985,311 字节。用 v5 `search-archive` 验证跨小时连续翻页 279 行和空时间窗。没有搬移、删除或替换 7072 的在线日志。
- **边界**。以上为合成数据、本机短时、单租户施压，链路抽查复用相同 50 个 ID，不能外推持续全负荷。仅已有历史正文参与启动摘要。非 ASCII 搜索和位图饱和后的成本、生产长日志、深翻页、Quack 以及线上冷热联查仍待评估。下一步可评估后台增量摘要和按权限查历史分区。

### 4.60 文本和多行采集、在线冷热联查、同实例上下文

2026-12-13。设计见 11.7.12，采集、查询及压测命令见[普通文本和多行堆栈](production-ingest.md#普通文本和多行堆栈)及[在线冷热联查](production-ingest.md#在线冷热联查)。已完成代码、本机构建与内嵌库端到端验证。未发布远端版本。

- **实现**。在原 Python 文件采集器中加入 UTF-8 单行、堆栈续行、时间戳起始分组，以及确认前保持原批次重试。Rust 为每租户挂载静态 Parquet 清单，冷热共用小时摘要，按时间选择文件，小页去重，优先热库。上下文按服务及实例在同一读事务中取相邻应用日志。增加中英文入口、当前行、归档标签、展开和失败重试。没有额外数据库服务或全文索引。
- **本地构建与存储验证**。在主工程执行 `MAVEN_OPTS="-Dmaven.repo.local=$HOME/.m2/repository" bash scripts/build.sh` 和 4.59 的 Java SelfTest，均通过。以新的目标库重复执行两次 4.59 的 JsonlMigrator，首次分别导入 46、105、18,547、46 条，第二次全跳过，零失败，四个原文件 SHA-256 未变。Rust 执行 `cargo fmt --check`、`cargo clippy --release --locked --offline --all-targets --no-deps -- -D warnings`、`cargo test --release --locked --offline`，49 项通过。本轮目录 `p=$PWD/logs/tier2`，用 `DUCKDB_LIB_DIR=$PWD/logs/log10.Oc79sV/v5 bash scripts/package-rust.sh "$p/final"` 打包。初版统计类型不匹配已修复。
- **协议与可靠性**。运行 `python3 scripts/check-application-logs.py`、`python3 scripts/check-log-tiers.py`（带独立 --binary 和 --output 参数）通过。覆盖 JSON、OTLP HTTP JSON、普通文本、纳秒及带时区时间、Java 堆栈、任意多行、截断行续写、超限、重命名轮转、脱敏、重放、冷库单独命中、重叠去重、逐行游标、相同毫秒、同实例限制、双租户隔离和重启。临时 `python3 "$p/test_replay.py"` 模拟 503 及同时追加，确认重试正文完全一致，随后送达新增行。Rust 单测额外验证旧 ERROR 距离边界、缺失或歧义实例及重复 ID 拒绝定位。
- **7072**。确认两租户写队列为空后，切换首次版本及添加旧 ERROR 锚点冲突保护的最终版本，均备份旧库，7072 和 4318 短暂重启。独立长测进程未停止。临时 `live-seed.py` 和 `ship-live` 为默认租户的 demo-import 实例构造导入示例，14 条归档和 15 条热记录。用 `exercise.py`、`checklive.py` 发出并核对 demo-order 200、慢请求和真实 500（Trace `2c061915d5be8647c043c07a71d47058`），关联 INFO、ERROR、HTTP 状态及异常堆栈均一致。临时 `browser.py` 在 Chromium 中文 1440×900 和英文 390×844 验证正文搜索、级别、前后页、双向跳转、空结果、模拟 503 重试、当前行、上下文展开至 29 条、冷侧反查和键盘关闭。截图保留在本机测试目录。
- **压测**。复用 4.59 的原始应用日志库，离线导出前 8 个 UTC 分区共 7,777,780 行（343,003,221 字节），用 HotLogSubset 新建热库 2,222,220 行并保留 100 万个 Span。独立双租户 HTTPS 进程，仅默认租户施压。执行接入文档中的 `benchmark-log-search.py --application --hours 10 --window 10 --clients 32 --rounds 100 --unique-misses --hint-hours 12`，带 --archive-root。混合和上下文轮加 --boundary 1700028000000，上下文轮再加 --context。每轮 3,200 次全部 HTTP 200，写入队列峰值 1、结束 0，零写失败、拒绝及回滚，空结果缓存命中 0。混合轮 700 页全部来自冷库、700 页同时含冷热、1,400 页来自热库，另有 400 次变化的未命中词。下表原始结果依次位于本机 `$p/{standard,repeat,mixed,around,final-ctx}/result.json`。

| 场景 | 查询/秒 | P95 / P99 ms | 启动 / 负载 RSS 峰值 MiB | 链路 P95 空载 → 压测 ms | 并行 INFO 写入 P95 ms |
|---|---:|---:|---:|---:|---:|
| 常规搜索 | 44.95 | 1062.73 / 1365.15 | 214.94 / 234.94 | 33.68 → 57.55（248 次） | 25.69（996 条） |
| 同版本常规搜索复跑 | 59.09 | 574.34 / 629.02 | 212.34 / 280.08 | 35.99 → 29.12（196 次） | 17.47（781 条） |
| 冷热混合搜索 | 52.76 | 653.61 / 704.95 | 206.81 / 300.19 | 37.79 → 28.28（220 次） | 17.34（876 条） |
| 上下文 | 90.03 | 542.39 / 619.17 | 213.09 / 277.38 | 31.04 → 23.41（131 次） | 16.28（516 条） |
| 增加旧事件冲突保护后复跑上下文 | 82.96 | 605.81 / 690.45 | 217.0 / 302.81 | 30.56 → 26.91（142 次） | 17.77（558 条） |

- **调优与边界**。早期上下文压测锚点贴近数据末端，后续不足 10 条，改在完整区间采样。相同 160 次小样本，避免无旧 ERROR 时的重复 Span 查询后 P95 从 2017.92 ms 降到 746.37 ms。另试验先取页再按 ID 二次查询，384 次混合 P95 568.81 ms，与原实现短测接近，保留原单语句查询。常规搜索两轮使用相同二进制，首轮日志和链路 P95 同时升高，复跑恢复，原因未确定。此处为本地合成短测，另有独立长测在运行。上下文复用 100 个锚点，链路抽查复用 50 个 ID。不能据此承诺持续负载表现。下一步评估不同关键词及日志大小、自动归档和清单热更新。未测试 Quack，不自动移动或删除热数据。

### 4.61 自动冷热分层、在线分区刷新、保留周期和中文检索

2026-12-13。设计见 11.7.13，代码、构建及本机内嵌 DuckDB 验收已完成。[配置和复测步骤](production-ingest.md#自动冷热分层与保留周期)。未提交或推送。

- Rust 的 `log_tiering.rs`、`log_archive.rs`、`main.rs` 增加按租户的只读刷新和可选自动归档。按 UTC 小时写入新版本 Parquet，核验并同步后切换清单，最后提交热库删除。独立总保留期默认无限。托管应用日志跳过通用清理。状态接口增加 `logTiering`。在 `log_search.rs` 和 `log_hints.rs` 中保护日志查询快照，增加相邻汉字对和原文精确搜索。沿用每小时 128 KiB 摘要预算。
- 最初在 256 MB 单租户预算的隔离库上删除带字符串主键的百万行小时，DuckDB 报 FATAL OOM，缩到 2,000 行仍复现。改为仅首次启用托管时事务转换表，保留非空约束，`log_keys.rs`、`ingest.rs`、`writer.rs` 实施单写线程、16 MiB 过滤器加批量精确去重。原默认库仍使用主键。初版压测误用字符串覆盖起始时间，修复后重跑。
- 从 `mini-apm/` 执行 `bash scripts/package-rust.sh logs/tier3/final`（DuckDB 库目录指向现有 `logs/log10.Oc79sV/v5`），Rust 子目录 `cargo fmt --check`、`cargo clippy --release --locked --offline --all-targets --no-deps -- -D warnings` 和 `cargo test --release --locked --offline` 通过，49 项测试通过。使用新包运行 `scripts/check-application-logs.py`、`scripts/check-log-tiers.py`、`scripts/check-log-lifecycle.py`。通过文本和多行、六级日志、脱敏、分页跨切换、重放、迟到合并、上下文、租户隔离、重启、到期清除、手工清理保护、外部挂载和卸载、非法清单继续读旧分区等检查。
- `MAVEN_OPTS="-Dmaven.repo.local=$HOME/.m2/repository" bash scripts/build.sh` 和 `mini.apm.agent.selftest.SelfTest` 通过。执行两次 `java -cp 'collector/target/classes:collector/target/lib/*' mini.apm.collector.storage.JsonlMigrator data logs/tier3/migration.duckdb`。首次导入进程 46、链路 105、指标 18,547、事件 46，均无失败。再次全部跳过，`shasum -a256 -c logs/tier3/before` 四份源文件通过。
- 本机 7072 和 4318 在双租户空队列时短暂重启，停服后复制库备份。沿用原 TLS、租户、只读挂载和 12 小时摘要，两个租户均完成首次轮询，未对演示库启用自动转表或过期清除。复核既有两条 200、一条 500 的链路和相关日志，异常堆栈仍在。演示样本 29 条，锚点上下文 21 条含冷行 10 条，时间段内“订单”命中 26 条，另一租户 0 条。

**归档中负载**。使用 `ApplicationLogSeed.java` 生成起点 `1797109200000` 的 10 个整小时、1,000 万条双语应用日志、100 万条单 Span 链路。执行上述文档中的 `benchmark-log-search.py --tier-start-ms 1797109200000 --application --hours 10 --window 10 --clients 32 --rounds 100 --hint-hours 12 --unique-misses`。双租户 HTTPS，主要对默认租户施压。共享 512 MB DuckDB 预算和 4 个线程，每租户两个读连接、一个日志执行席位。客户端在队列中的等待计入端到端延迟。每 7 秒检查，热窗口 7 小时，无过期删除。八种查询含六种中文正文条件、最近记录及变化的无匹配词。

| 最终轮阶段 | 搜索次数 | 搜索 P95 ms | 链路次数 | 链路 P95 ms | 写入次数 | 写入 P95 ms | 进程 RSS 峰值 MiB |
|---|---:|---:|---:|---:|---:|---:|---:|
| 首次归档前 | 287 | 1043.61 | 58 | 26.13 | 61 | 18.95 | 376.39 |
| 三次执行中 | 121 | 1350.46 | 35 | 213.99 | 37 | 177.57 | 458.83 |
| 任务间隙 | 779 | 955.96 | 178 | 27.55 | 191 | 18.36 | 433.95 |
| 末次归档后 | 2013 | 631.89 | 491 | 28.81 | 533 | 18.74 | 457.34 |
| 全程 | 3200 | 761.77 | 762 | 33.08 | 822 | 19.89 | 458.83 |

- 本机结果 `mini-apm/logs/tier3/run3/result.json`。启动至就绪含首次转表和摘要 36.39 秒，启动采样峰值 383.59 MiB。查询负载 62.206 秒，51.44 次/秒，P99 1179.63 ms。无搜索错误，写队列峰值 1，结束 0，无拒绝、失败或回滚。50 次独立链路查询 P95 30.35 ms。三轮耗时 1601、1601、1432 ms，按请求起始时间分组，RSS 约每 100 ms 采样。12 小时摘要 1.5 MiB，跳过 2500 个小时次。
- 三个冷分区合计 3,000,000 行、128,086,736 字节，热行 7,000,822，包含 822 条新写入。十个标记逐一命中，另一租户为空。关闭压测库后使用临时 `logs/tier3/Verify.java` 只读核对原库与冷热并集，十个原始小时逐小时行数及九个字段的行哈希异或汇总一致。
- 先前试跑 `logs/tier3/run2/result.json` 使用已转换库、较低链路采样频率，3,200 次全部通过，归档期间搜索 P95 1288.56 ms、链路 148.44 ms（14 次），全程峰值 431.31 MiB。最终轮降低 ZSTD 压缩级别并将链路抽查间隔缩短到 50 ms，两轮无法单独归因压缩参数。短测中归档对链路、写入尾延迟的影响明显，最终轮归档中链路仅 35 次，不能外推 SLA。下一步验证分批限制归档 I/O、长跑下过滤器饱和和故障注入。未覆盖 Quack、生产日志分布、断电及长周期留存。

### 4.62 归档限速、链路查询预留、中文倒排与存储监控

2026-12-13。设计见 11.7.14。已完成代码、离线构建和本机内嵌库验收。未提交或推送。配置见[归档限速和存储视图](production-ingest.md#归档限速和存储视图)。

- `log_tiering.rs`、`log_archive.rs` 改为大分区分片写入，结合实时排队和活跃链路在分片边界让行，逐片检查范围后仍按整小时发布。读取按时间裁剪文件，旧单文件清单仍可读。`main.rs`、`read_queue.rs` 在多连接内嵌库中分开控制链路和普通请求，不增加读连接。`log_hints.rs`、`log_search.rs` 增加分钟倒排和多词交集，保留原文复核与失效保护。单 HTML 在「系统与存储」展示容量、压缩抽样、分片进度、策略和读席位。「日志中心」增加空格分词全匹配。
- 在 `mini-apm/` 使用既有 DuckDB 库目录 `logs/log10.Oc79sV/v5`，运行 `bash scripts/package-rust.sh logs/tier4/final`。Rust 子目录执行 `cargo fmt --check`、`cargo clippy --release --locked --offline --all-targets --no-deps -- -D warnings` 及 `cargo test --release --locked --offline`，最终 51 项通过。早期 Clippy 指出查询枚举过大，已将大分支装箱。两项取消测试仍读旧准入计数，改为检查链路队列并增加耗尽普通席位的隔离测试。
- 最终包运行 `scripts/check-application-logs.py`、`scripts/check-log-tiers.py`、`scripts/check-log-lifecycle.py`，日志重放、脱敏、冷热重叠与上下文、分区替换、到期清理、重启、租户隔离、多词和元数据断言通过。`bash scripts/build.sh`（本机 Maven 离线缓存）、Java SelfTest 通过。两次 JsonlMigrator 到 `logs/tier4/migration.duckdb`，首次导入进程 46、链路 105、指标 18,547、事件 46，二次全跳过。四份原始文件 SHA-256 不变。
- 本机 7072、4318 在空队列时备份并重启，先验证存储页，再更新到含多词模式的最终包。原只读挂载、TLS 和双租户配置不变。Playwright 检查中文桌面 1440×900、英文移动 390×844、筛选翻页、详情与上下文、存储刷新失败和日志 503 重试。初测切换 URL 的异步加载与筛选竞争，改用页面重置并等待响应。初版多词断言错用单词计数，核对正文后确认“订单”26 条，“订单 已校验”24 条，冷热各 12 条。独立自动归档实例页面轮询后显示热 64、冷 192、热窗口 12 h、总窗口 168 h。实发 Node 和 Python 经 8081 到 8082，各 8 个 Span，服务、组件、时间与父子关系通过。最终真实 500 的 Trace ID 为 `9a04798a657f59210f448b3142f6ba06`，堆栈、应用 ERROR 和请求日志同一 Span，另一租户为空。

**千万条复测**。在独立双租户 HTTPS 实例复用 4.61 原始双语库及 100 万条链路，执行 `scripts/benchmark-log-search.py --tier-start-ms 1797109200000 --application --hours 10 --window 10 --clients 32 --rounds 100 --hint-hours 12 --unique-misses`，共享 512 MB 引擎预算、4 线程，每租户两读连接。按当前整点计算热窗口 8 h，迁移的三个原始小时与上轮相同。每 7 秒检查，默认让行 60 ms。以下为 `logs/tier4/run2/result.json`，按请求开始时刻分组，含主动等待时间，RSS 为约 100 ms 采样的收集端进程峰值。

| 阶段 | 搜索次数 / P95 ms | 链路次数 / P95 ms | 写入次数 / P95 ms | RSS MiB |
|---|---:|---:|---:|---:|
| 归档前 | 243 / 699.54 | 52 / 34.46 | 61 / 17.85 | 397.19 |
| 归档中 | 313 / 977.38 | 87 / 83.80 | 93 / 76.41 | 415.08 |
| 任务间隙 | 726 / 740.42 | 181 / 36.43 | 202 / 18.35 | 403.52 |
| 归档后 | 1918 / 767.51 | 502 / 35.23 | 574 / 17.66 | 317.84 |
| 全程 | 3200 / 852.08 | 822 / 42.35 | 930 / 25.26 | 415.08 |

- 最终轮首次就绪 45.69 秒，含转表和索引构建，启动 RSS 389.03 MiB。查询 65.688 秒，48.72 次/秒，P99 971 ms。搜索全成功，写队列峰值 1、结束 0，无拒绝、失败和回滚。33 次让行合计 2369 ms。归档 2786、2721、2753 ms，30 个文件共 128,100,406 字节，12 个文件抽样列块压缩约 4.06 倍。热库 7,000,930 条含新增 930 条。关库后通过 `logs/tier4/Second.java` 只读对比原库及冷热并集，十个原始小时各百万条，逐小时九字段哈希异或汇总一致。先前 `run1` 归档期链路 P95 64.10 ms、搜索 1134.07 ms、全程搜索 880.08 ms、RSS 412.27 MiB，逐小时核对也通过。
- 中文专项在 `logs/tier4/rare.py` 中用两份原始热库副本，2 线程、256 MB、单客户端，预热一次后各 20 次查询“小时切换核验”。关闭摘要与倒排时 P95 208.08 ms，开启 12 h 时 34.58 ms，十条 ID 顺序相同。最终冷热压测结束后另查 15 次 P95 41.08 ms。该模板只有 26 个汉字对，倒排位图 2496 字节，不代表生产词表。尚未做字典语义分词。
- 与 4.61 相比归档期间链路和写入尾延迟下降，归档总时间从 4.63 秒增至 8.26 秒，全程搜索 P95 从 761.77 ms 增至 852.08 ms。两次本机短测不能证明生产 SLA。下一步评估高词汇量、持续写入和压测跨整点，关注分片文件数、长时间积压和共享 CPU/I/O 竞争。

### 4.63 日志查询提速、中文分词、增量倒排与组合查询

2026-12-13。设计见 11.7.15。代码、构建、内嵌库本机验收完成，未提交或推送。配置和可复现命令见[日志中心](production-ingest.md#日志中心)。结果目录位于 `mini-apm/logs/tier5/`，运行数据不入库。

- 用 DuckDB JDBC 对照 `EXPLAIN ANALYZE`。原双列半连接会扫描 100 万行 Span。修改 Rust 的 `db.rs`、`log_search.rs`，先按页内非空 Trace ID 过滤再用双 ID 核对。增加限额的短期首页缓存和范围裁剪。分区发布、日志及链路写入按影响范围失效。默认 4 MiB 每租户，可设 `MINI_LOG_PAGE_CACHE_KIB=0` 关闭。
- `log_terms.rs` 和 `main.rs` 增加内置小词表，无外部依赖。`log_hints.rs`、`writer.rs`、`log_tiering.rs` 维护滚动小时摘要和双字分钟倒排，处理迟到、重放、过期和清单更新。默认不开启预热。启用后写入成功再增量维护。多条件取交集，多级别取并集，任一词只在所有选项都有索引时做分钟剪枝。单 HTML 提供中英文筛选、分词结果、高亮和增量处理计数。
- 在 `mini-apm/` 用本机 DuckDB 动态库执行 `bash scripts/package-rust.sh logs/tier5/final`。最后仅修正手机端控件宽度与提示，重新打包到 `logs/tier5/latest`。在 Rust 目录执行 `cargo fmt --check`、`cargo clippy --release --locked --offline --all-targets --no-deps -- -D warnings`、`cargo test --release --locked --offline`，54 项通过。运行 `scripts/check-application-logs.py`、`scripts/check-log-tiers.py`、增加断言后的 `scripts/check-log-lifecycle.py`，传入独立的 `--output` 和 `--binary`。首次并行校验时两个测试实例超过 10 秒就绪等待，改串行重跑通过。已验证六级日志、脱敏、冷热联查、游标、跨小时补位、重复上报、过期、恢复、租户隔离及外部清单切换。
- 运行 `bash scripts/build.sh`（本机离线 Maven 仓库）与 Java SelfTest，通过。运行 `java -cp 'collector/target/classes:collector/target/lib/*' mini.apm.collector.storage.JsonlMigrator data logs/tier5/migration.duckdb`。为隔离本机压测暂停临时迁移进程后，指标第 7251 行出现一次确认超时。换用 `replay.duckdb` 连续重跑两次，首次导入进程 46、链路 105、指标 18547、事件 46，无失败，第二次全部跳过。用 `logs/tier5/Count.java` 双向 EXCEPT 对比两个指标表，均为 18547 个快照、148854 条明细，差异为 0。原始四个 JSONL 的 `shasum -a256 -c` 均通过。此次未改变迁移器出现超时时推进进度的行为。
- 确认两租户写队列和普通查询队列为空后备份本地数据库并启动 7072/4318，保留 TLS、双租户、只读归档和 12 小时索引。运行 `python3 logs/tier5/exercise.py`、`checklive.py` 和 `web-final.py`。两条 Node/Python → Java → Java 真实请求各 8 个 Span，节点归属、时序、父子关系、慢请求、进程和指标回读通过。真实 500 的 Trace ID 为 `908c9f2ca1de4c6fbdc0e0e8adcb81c3`，Span ID 为 `e748f7185883508e`，请求日志、应用 ERROR、异常堆栈一致，另一租户查询为空。Playwright 验证中文 1440×900、英文 390×844，覆盖“订单校验”24 条冷热各半、排除、任一词、多级别、翻页、空态、上下文、存储页、503 重试、双向跳转。首次手机英文选项截断，改为整行并复验。

**本机压测**。独立 HTTPS 实例、两个租户合计 DuckDB 预算 512 MB（低内存轮 384 MB）、4 个 DuckDB 线程，32 个搜索客户端持续轮换 8 类查询。独立循环查真实存储的单 Span 合成链路和写单条应用日志，另一个租户检查隔离。每次测试有 10 小时双语日志共 1000 万条、100 万条链路。归档 3 个完整小时，每小时 100 万行，合计 30 个 Parquet 分片。下表时延单位为 ms，RSS 为收集进程采样峰值 MiB，不含负载端、就绪前转换或其他进程。

| 轮次 | 查询数 | 秒 | 次/秒 | 全程日志 P95 | 归档日志 P95 | 归档链路数 / P95 | 归档 RSS | 全程 RSS |
|---|---:|---:|---:|---:|---:|---:|---:|---:|
| 4.62 常规 | 3200 | 65.69 | 48.72 | 852.08 | 977.38 | 87 / 83.80 | 415.08 | 415.08 |
| 关闭首页缓存，中间构建 | 6400 | 44.98 | 142.27 | 289.88 | 399.09 | 87 / 76.40 | 417.98 | 418.34 |
| 常规 | 12800 | 61.47 | 208.25 | 201.06 | 317.54 | 84 / 64.41 | 436.97 | 441.03 |
| 组合，已转表 | 9600 | 52.26 | 183.69 | 263.46 | 383.54 | 82 / 102.01 | 432.78 | 441.33 |
| 组合，原始库 | 12800 | 65.39 | 195.74 | 228.32 | 321.18 | 81 / 68.98 | 517.73 | 518.48 |
| 组合，已转表，384 MB | 9600 | 81.47 | 117.83 | 317.13 | 436.79 | 84 / 66.51 | 367.55 | 378.94 |

- 在 `mini-apm/` 执行 `python3 scripts/benchmark-log-search.py --tier-start-ms 1797109200000 --application --hours 10 --window 10 --clients 32 --hint-hours 12 --unique-misses`。常规轮使用 `--binary logs/tier5/final/mini-apm-collector --fixture logs/tier3/zh.duckdb --rounds 400 --output logs/tier5/run2`。组合轮新增 `--segmented`，对每页校验词项、级别、服务、Logger 和排除条件，已转表副本跑 300 轮，原始库用 latest 包跑 400 轮。中间构建 v2 使用已转表副本加 `--rounds 200 --cache-kib 0`，保留空结果优化，不能视为完全禁用索引。旧版为 100 轮，新版提高轮数使查询覆盖三次归档。另用 latest 包对已转表副本执行低内存测试，增加 `--segmented --rounds 300 --duckdb-mb 384 --cache-kib 1024`，结果在 `logs/tier5/lighttest/result.json`。未修改 7072 默认预算。与同样已转表、9600 次组合查询的 512 MB 轮相比，低内存轮峰值减少 62.39 MiB，首页缓存命中从 4136 降至 1371，吞吐降低约 36%。两项预算一起调整，无法分别归因。
- 常规轮就绪 47.42 秒，启动 RSS 390.69 MiB。查询全部成功，写队列峰值 1、结束 0，未拒绝、失败或回滚。常规轮前 3200 个完成请求 198.36 次/秒，P95 231.65 ms，只覆盖部分归档。全程链路 P95 34.53 ms，写入 P95 20.26 ms。归档耗时 2535、2547、2355 ms。热库 7000876 行，含 876 条新增。常规轮与两轮 512 MB 组合使用 `java -Xmx128m --class-path 'logs/tier5/jdbc/*' logs/tier5/Second.java logs/tier5 1797109200000` 及 `Combined.java`、`Raw.java` 只读核对。排除新增后 10 个小时各 100 万行，九字段逐小时 XOR 哈希均与原库相等。此为一致性抽查，不能证明防篡改。
- 常规轮首页缓存命中 5168 次，未命中 7633 次，入口计数含探测。此前版本无首页缓存。并发结束后逐次扩大时间上界避免首页复用，稀疏中文查询 15 次 P95 23.84 ms，未计入吞吐。词表样本只有 26 种相邻汉字对，12 小时位图 2496 字节，小时摘要另占 1.5 MiB。日志模板重复、写入位于查询窗口外，没有并发写入新 Span。频繁写入链路、窗口内迟到数据或分区切换会降低缓存复用。
- 本机同时运行其他任务，单次采样不能外推生产 SLA。常规轮归档前日志 P95 441.41 ms、链路 P95 82.21 ms。两轮组合测试的归档链路 P95 分别为 102.01 和 68.98 ms，样本量只有 82 和 81。原始库组合轮开始时有临时迁移任务，测量期间已暂停。DuckDB 配置值只约束引擎预算，原始库组合轮收集进程 RSS 达 518.48 MiB。下一步应控制启动冷读及归档写盘竞争，在真实词汇分布和持续写入 Span 的负载下重复测量。

### 4.64 持续 Span 写入、归档链路延迟与大词表检索

2026-12-13。设计见 11.7.16。已完成代码、构建和本机内嵌版验收，未提交或推送。复测方法见[持续写入与大词表混合复测](production-ingest.md#持续-span-写入与大词表混合复测)。独立输出目录 `mini-apm/logs/tier6/`。

- `collector-rust/src/log_search.rs`、`writer.rs` 按页内 Trace ID 指纹和在途写入决定失效。空旧 ERROR 表跳过关联查询，首次写入后恢复旧记录解析。服务范围可能变化时保守淘汰。`log_hints.rs` 在精确表满后按需追加两组固定大小的散列位图，保留脱敏后原文复核。`queries.rs` 优先从一份按 ID 取出的 Span 集合还原完整链路，不依赖重复查询同一 ID 的结果缓存。`main.rs`、`log_tiering.rs` 加入慢链路反馈，让行时间仍有上限。
- 使用现有动态库目录 `logs/log10.Oc79sV/v5`，在主工程执行 `bash scripts/package-rust.sh logs/tier6/v2`，Rust 子目录执行 `cargo fmt --check`、`cargo clippy --release --locked --offline --all-targets --no-deps -- -D warnings` 和 `cargo test --release --locked --offline`，57 项通过。包含完整和残缺链路、逆序片段、服务和语言、旧 JDBC 脱敏、迟到写入、词表溢出、分钟交并和跨时段轮转。
- `python3 scripts/check-application-logs.py`、`check-log-tiers.py`、`check-log-lifecycle.py` 使用 v2 包和不同的临时目录验证，均通过。额外验证无关 Span 不驱逐已缓存页面，迟到关联从缺失变为匹配，再变为歧义，首条旧 ERROR 写入前后的空结果及重启恢复正确。执行 `bash scripts/build.sh`、Java SelfTest 通过。两次运行 `java -cp 'collector/target/classes:collector/target/lib/*' mini.apm.collector.storage.JsonlMigrator data logs/tier6/migration.duckdb`，首次导入进程 46、链路 105、指标 18547、事件 46，失败 0，第二次全跳过，四个原始 JSONL 的 SHA-256 未变。
- 确认队列空闲后备份两租户数据库并重启 7072、4318，保留 TLS、只读冷归档和原预算。运行 `python3 logs/tier6/exercise.py` 和 `checklive.py`，真实 Node/Python 经两级 Java 各 8 个 Span，服务、父节点和时序正确。普通和慢请求、指标、进程和租户隔离通过。真实 500 的 Trace ID 为 `a4d508c0a90ca01e56db52246c9214d7`，Span ID 为 `1ed8151468ea7e98`，HTTP 500、请求日志、应用 ERROR 和异常堆栈吻合。临时验证脚本的状态变量曾遮蔽同名函数，修正后重跑通过。

**千万级混合压测**。运行 `scripts/fixtures/ApplicationLogSeed.java` 加 `--large-vocabulary`，起始时间 1797109200000，构造 10 个小时共 1000 万行、100 万条单节点链路和 65536 种双字组合。按文档运行 `scripts/benchmark-log-search.py`，32 个日志查询客户端附加链路详情、应用日志和 8 节点链路写入各一路，12 小时倒排，3 个完整小时自动归档。旧版用 `logs/tier5/latest`，新版用 `logs/tier6/v2`。标准配置为双租户共享 512 MB、4 个数据库线程，每租户 4 MiB 首页缓存。每客户端 200 次查询，相近时长轮改 400 次。加长轮第一次因临时输出目录与启动脚本同名而未启动，改用 `longrun` 重跑。下表吞吐只计日志搜索，延迟单位 ms，RSS 单位 MiB。

| 轮次 | 查询数 | 秒 | 首页命中 | 次/秒 | 日志 P95 / P99 | 归档日志 P95 | 归档链路数 / P95 | 大词表 P95 | RSS 峰值 |
|---|---:|---:|---:|---:|---:|---:|---:|---:|---:|
| 4.63 基线 | 6400 | 82.33 | 0.42% | 77.74 | 622.63 / 955.65 | 1933.70 | 92 / 138.47 | 107.17 | 454.53 |
| 新版同请求数 | 6400 | 40.06 | 43.42% | 159.77 | 328.79 / 1112.02 | 862.21 | 125 / 101.67 | 10.08 | 422.66 |
| 新版相近时长 | 12800 | 84.56 | 43.44% | 151.37 | 407.30 / 947.80 | 753.57 | 135 / 93.95 | 28.79 | 418.22 |

- 三轮标准配置全部成功，队列峰值均为 2，结束 0，写入失败、拒绝和回滚均为 0。中间版本 `trial` 首页命中 26.22%，消除空旧表的保守失效后达到 43% 以上。混合并发期间每 64 次查询有 1 次变换双字词项，基线 100 次 P95 为 681.54 ms，加长轮 200 次 P95 为 404.59 ms。新增 Span 与搜索页无关联，新日志在查询窗口之外。大词表专项在并发结束后测 20 个不同的双字键，逐条核对各 100 行的时间和顺序。合成词表仅验证检索选择性，不能评价自然语言分词准确率。
- 相近时长轮对比基线，链路全程 P95 从 42.87 降到 22.69，3 小时归档耗时从 10.907 增到 11.973 秒。写入是闭环负载，Span 速率从 190.16 降至 176.26 个/秒，8 节点链路写入 P95 从 32.12 增至 48.37，单条日志写入 P95 从 32.09 增至 57.72。同请求数轮日志 P99 回退。归档中个别写入仍有秒级等待。另有同机任务在运行，未做生产长稳验证。
- 低内存轮次 `small` 和 `fewer` 采用 `--duckdb-mb 384 --cache-kib 1024`，总线程数分别为 4 和 2。两次各出现一次 Span 上报 HTTP 503，均仅发布第一小时，后续归档失败，未纳入成功轮次。现有日志只有存储写入和维护错误摘要，无法确认是否为 OOM。7072 继续使用 512 MB 数据库预算。
- 关库后执行 `java -Xmx128m --class-path logs/tier6/duckdb.jar logs/tier6/Check.java logs/tier6 1797109200000 new longrun`，以只读方式比较原始库和新版本两轮冷热合并结果。10 小时逐小时均为 100 万行，9 列聚合 XOR 校验值相同。两轮新增 788 / 1863 条链路，分别保留 6304 / 14904 个 Span，每条 8 个。
- 下一步在固定上报速率、查询覆盖实时写入窗口的条件下验证日志与 Span 同时写入的尾延迟，跟踪归档提交、磁盘同步及检查点开销。

### 4.65 固定到达速率下的批量写入、滚动查询与归档

2026-12-13。设计见 11.7.17，复测命令见[固定速率滚动窗口](production-ingest.md#固定速率滚动窗口)。本机内嵌 DuckDB，未提交或推送。以下路径以主工程为基准，测试输出在 `logs/tier7/`。

- `collector-rust/src/ingest.rs` 为托管表已知新事件增加排序后直接追加，可能重放时仍比对完整 ID。`writer.rs` 将排队计入合批时限，已有批量的请求缩短等待。`log_tiering.rs` 同时考虑正在运行和近期较慢的写事务。`log_search.rs` 按六个级别保存时钟上界，对已完成和在途页面裁剪可复用区间，将一分钟首查窗口移至可能命中的最后时刻。原有单写者、缓存字节预算、租户隔离和提交回执语义不变。
- `scripts/benchmark-log-search.py` 增加定时批量写、滚动窗口、最新记录断言和逐分钟分位数。用 `logs/tier6/rich.duckdb` 的新副本，起始时间 1797109200000，1000 万条应用日志、100 万条单节点链路、65536 种合成中文双字词，32 个 HTTPS 日志搜索客户端，另查链路详情，2 个写入流各 4 个连接。每流每秒 10 批，每批 32 条应用日志或 4 条各含 8 个 Span 的链路。每 64 次搜索一次大词表查询，其他查询随日志时钟滚动。目标写入速率各 320 条/秒。写入 P95 从计划时刻算到 HTTP 回执。日志写入都是 INFO，新链路 ID 独立。两租户共享 4 个 DuckDB 线程，默认租户受压，另一租户验证隔离。首页缓存每租户 4 MiB，中文倒排 12 小时。
- `base768` 使用 `logs/tier6/v2/mini-apm-collector`，其余成功轮使用本轮打包版本。短轮用 `--fixed-seconds 120 --batch-hz 10 --tier-interval 22 --duckdb-mb 768`，长轮用 `--fixed-seconds 600 --batch-hz 10 --tier-interval 145 --duckdb-mb 512`。每轮成功归档三个小时。QPS 仅计成功的搜索，时间包含最后请求排空。表中延迟均为 P95 毫秒，写入列为应用日志批次 / Span 批次，RSS 为收集端进程采样值，不含压测客户端。归档时段按维护起止时间划分，包含让行。

| 轮次 | 预算 MB | 秒 | 查询数 | QPS | 首页命中 | 搜索 | 全程写入 | 归档写入 | 归档链路 | RSS MiB |
|---|---:|---:|---:|---:|---:|---:|---:|---:|---:|---:|
| base768 | 768 | 125.42 | 4272 | 34.06 | 0.12% | 5495.60 | 266.96 / 267.02 | 4202.33 / 4202.83 | 44.81 | 578.84 |
| match768 | 768 | 120.04 | 91503 | 762.28 | 81.65% | 73.01 | 425.96 / 425.42 | 1381.91 / 1381.25 | 43.85 | 582.36 |
| async768 | 768 | 120.03 | 100079 | 833.77 | 82.12% | 58.46 | 319.01 / 318.99 | 876.95 / 877.11 | 41.10 | 545.81 |
| long512 | 512 | 600.04 | 508423 | 847.31 | 81.99% | 58.07 | 47.91 / 51.03 | 333.89 / 334.25 | 43.29 | 452.47 |
| async512 | 512 | 600.18 | 432196 | 720.11 | 81.15% | 75.38 | 538.06 / 520.43 | 363.92 / 363.97 | 38.24 | 453.05 |

- 失败与中间轮次。旧版 `base` 和 `diag` 在 512 MB 下遇到写入 503，诊断副本仅使用合成数据，记录到事务提交无法固定 256 KiB 内存块，租户已用 244.2 MiB / 244.1 MiB。带临时内存统计的 `probe512` 未对安静级别的尾部扫描进行收窄，写入及归档完整，但有 21 个查询被准入队列拒绝。两类失败均不纳入成功表。中间版 `match768` 解决长窗口回扫及查询失败，但全程写入 P95 高于旧版，最慢提交 3456 ms。
- 使用现有 `logs/log10.Oc79sV/v5` 动态库，执行 `bash scripts/package-rust.sh logs/tier7/v2` 和 `bash scripts/package-rust.sh logs/tier7/v3`，分别在 Rust 子目录运行 `cargo fmt --check`、`cargo clippy --release --locked --offline --all-targets --no-deps -- -D warnings`、`cargo test --release --locked --offline`，各 59 项通过。`python3 scripts/check-application-logs.py`、`check-log-tiers.py`、`check-log-lifecycle.py` 各用两版包和新目录跑通，含跨级别复用、迟到及未来时间戳、重放、重启和冷热切换。
- `MAVEN_OPTS="-Dmaven.repo.local=$HOME/.m2/repository" bash scripts/build.sh` 和 Java SelfTest 通过。两次执行 `java -cp 'collector/target/classes:collector/target/lib/*' mini.apm.collector.storage.JsonlMigrator data logs/tier7/migration.duckdb`，首次导入进程 46、链路 105、指标 18547、事件 46，第二次全部跳过，失败 0，四个原始 JSONL 的 SHA-256 不变。
- 最终采用 v2（`match768`、`long512`），保持引擎自动检查点。v3 试验版（`async768`、`async512`）复用归档连接，每两秒检查 WAL，达到 2 MiB 时尝试主动检查点，保留 8 MiB 自动阈值。短轮 6 次主动检查点成功，长轮 44 次有 5 次失败，后续恢复，具体原因未采集。虽然两轮写入及归档均完成，长轮全程写入 P95 明显更高，未采用额外任务。v3 长轮开头约 20 秒与上一轮只读核对重叠，第一分钟日志写入 P95 为 6155.12 ms，第二分钟为 18.45 ms，不将差异全部归因于检查点。
- `long512` 两路各 6000 批，实际各 319.98 条/秒。写队列峰值 8、结束 0，拒绝、失败及回滚均为 0。写入计划时刻落在归档期的每流 90 批，合计归档 8.992 秒。归档期间日志检索 P95 为 89.99 ms，RSS 采样峰值 450.25 MiB。全程向前复用 416855 次，全部命中 416863 次。全程日志和 Span 批写 P99 仍为 654.63 和 753.84 ms，首分钟日志批写 P95 为 946.73 ms，最慢一次提交 3.36 秒。短轮同预算对照的全程写入 P95 从约 267 ms 增至 426 ms，归档期间则下降约 67%。长轮与短轮时长、归档间隔和预算不同。机器同期还有另一项压测，v2 长轮部分时段有低优先级构建和回归任务。这些数据不能直接外推到生产 SLA。
- 执行 `java -Xmx128m --class-path logs/tier6/duckdb.jar scripts/fixtures/VerifyLogMix.java logs/tier6/rich.duckdb 1797109200000 logs/tier7/{base768,match768,long512,async768}` 和单独的 `async512`。五轮均关库重读，冷热合并后 10 个原始小时逐小时计数和九列聚合哈希一致。每个短轮新增 38400 条去重日志和 4800 条完整链路，每个长轮 192000 条去重日志和 24000 条完整链路，每条 8 个 Span。
- 取消候选版的额外轮询后执行 `bash scripts/package-rust.sh logs/tier7/stable`、fmt、Clippy 和 59 项测试通过。与 v2 包比较 Collector 和动态库逐字节一致。确认空闲并备份两租户数据库后，执行 `python3 logs/tier7/deploy.py stable`，本机 7072 / 4318 使用此包，原有只读冷分区和 TLS 保持不变。压测使用独立自动归档库。执行 `python3 logs/tier7/exercise.py` 和 `python3 logs/tier7/checklive.py`，真实 Node、Python 经两层 Java 均为 8 个 Span，服务、时序、父节点、普通与慢请求、指标、进程及隔离通过。500 链路 `079757302c74094e00e8c5cb5573021b` 节点 `8d9eb27e8d42da7a` 的应用 ERROR、请求日志和异常堆栈吻合。滚动十分钟窗口再查同一条 ERROR，`rollingHits` 由 0 升至 1。
- 后续按生产日志级别、独立租户同时受压和不同磁盘重放，优先跟踪首次检查点前后的长尾与写入排队，延长至跨整点连续测试。

### 4.66 批量写入长尾与归档提交停顿

2026-12-13。设计见 11.7.17。沿用 4.65 的负载与 [固定速率滚动窗口](production-ingest.md#固定速率滚动窗口) 命令，工作目录为 `mini-apm/`。本轮输出在 `logs/tier8/`，上轮基线取自 `logs/tier7/long512/result.json`。未改变原有 7072、4318 和长期测试实例，未提交或推送。

- **代码**。在 `collector-rust/src/log_tiering.rs` 按小时记录导出、最慢单片、热表删除、清单发布、提交和 WAL 采样。`writer.rs` 复用现有小预算内嵌自动分层条件。大批删除在分片导出前临时提高本租户的自动检查点阈值，最高 24 MiB。写线程发送回执后低频检查，WAL 回落再尝试恢复 4 MiB。`db.rs` 和 `main.rs` 共用 WAL 大小读取。收集端没有增加线程、存储副本或依赖。保留事务提交后应答、先持久化清单再提交删除的顺序。
- **压测与验收**。`scripts/benchmark-log-search.py` 增加每次归档和后 5 秒分位数、合并恢复窗口、全程最慢批次及两个可选门限。`scripts/check-log-lifecycle.py` 校验小批次保持原有阈值及计时。运行 `python3 -m py_compile scripts/benchmark-log-search.py scripts/check-log-lifecycle.py`。用旧报告回放两流超限，另测单流超限、RSS 超限、缺样本及关闭门限，结果符合预期。
- **定位**。临时关闭并行 vacuum 的短轮 `one` 中，第二次删除百万行只用 1.68 ms，提交耗时 442.92 ms。恢复原先的 1 个任务。候选包 `p2` 在删除前提高阈值，145 秒短轮 `two` 归档写入 P95 为 80.04 / 86.40 ms，峰值 393.80 MiB，其中单次 Span P95 最高 106.56 ms。600 秒 `long` 复测未通过，发现第一和第三次维护期间 WAL 大小回落，第三次删除前 WAL 已达 19.76 MiB。两次归档期间的日志写入 P95 分别为 402.95、754.56 ms。由此将调整提前至导出前并增加恢复逻辑，不再让较高阈值持续到下一次大批删除。
- **长测命令**。使用 `logs/tier6/rich.duckdb` 的新副本和起始毫秒 1797109200000。每轮执行 `python3 scripts/benchmark-log-search.py`，参数为 `--application --hours 10 --window 10 --clients 32 --segmented --span-writes --large-vocabulary --hint-hours 12 --unique-misses --fixed-seconds 600 --batch-hz 10 --tier-interval 145 --duckdb-mb 512 --duckdb-threads 4`，另指定对应的 `--binary`、`--fixture`、`--tier-start-ms` 和全新 `--output`。后续轮次开启 `--max-archive-write-p95-ms 100 --max-rss-mib 500`。两租户共享 DuckDB 预算，默认租户受压。32 路日志搜索并发，另有链路详情和两路固定写入。每流每秒 10 批，分别写 32 条 INFO 或 4 条各 8 个 Span 的链路，写入计时从计划发送时刻算到收到 HTTP 回执。RSS 约每 100 ms 采一次，仅统计收集端进程。另按约 100 ms 读取 WAL 文件大小，文件回落用于辅助定位，无法单独证明停顿原因。

- **提交前让行**。第二轮 `v2` 的合并 P95 在 100 ms 内，但单次分区仍有 110.24 / 110.36 ms。第三版 `v3` 在活跃批写时等待一个写入空隙，最长预算 120 ms，释放发布锁后才开始等待。该等待计入维护总时长，单列为 `commitYieldUs`。对应的 `yield600` 进程在手动中断后未继续，最后记录 300 秒、253781 次查询、200 万行归档，没有完整报告。保留该库及 WAL，使用同版二进制和参数在 `yield-full` 新目录重新跑满。
- **构建与测试**。使用本地 `logs/log10.Oc79sV/v5` 动态库。执行 `bash scripts/package-rust.sh logs/tier8/v3`，在 Rust 目录执行 `cargo fmt --check`、`cargo clippy --release --locked --offline --all-targets --no-deps -- -D warnings`、`cargo test --release --locked --offline`，61 项通过。包含估算上下界、饱和计算、跨连接恢复、采样间隔和维护锁占用时跳过。使用 v2 和 v3 包执行 `python3 scripts/check-application-logs.py`、`check-log-tiers.py`、`check-log-lifecycle.py`。v2 首次启动等待超时，未确认原因，之后新目录重跑通过。v3 三项通过，覆盖重放、迟到、重启恢复、冷热联合、保留、租户隔离及清单异常回退。
- **迁移**。执行 `MAVEN_OPTS="-Dmaven.repo.local=$HOME/.m2/repository" bash scripts/build.sh` 和 Java SelfTest 通过。两次执行 `java -cp 'collector/target/classes:collector/target/lib/*' mini.apm.collector.storage.JsonlMigrator data logs/tier8/migration.duckdb`，首次导入进程 46、链路 105、指标 18547、事件 46，第二次全部跳过，失败 0，四份原始 JSONL 经 `shasum -a256 -c` 核对无变化。

**全程测量**。各延迟列为 P95 / P99，单位 ms。QPS 只计成功的日志搜索。基线对应上一节，同机不同时间运行。

| 版本 | 报告目录 | 成功搜索 | QPS | 搜索 | 日志批写 | Span 批写 | 链路详情 | RSS MiB |
|---|---|---:|---:|---:|---:|---:|---:|---:|
| 4.65 基线 | `long512` | 508423 | 847.31 | 58.07 / 101.08 | 47.91 / 654.63 | 51.03 / 753.84 | 3.86 / 28.32 | 452.47 |
| p2 | `long` | 471224 | 785.33 | 70.73 / 109.41 | 39.14 / 481.89 | 39.86 / 504.83 | 4.08 / 33.28 | 429.88 |
| v2 | `final` | 494023 | 823.25 | 62.22 / 102.83 | 39.81 / 555.45 | 42.53 / 603.28 | 3.18 / 23.40 | 456.14 |
| v3 | `yield-full` | 517635 | 862.66 | 58.21 / 88.60 | 30.62 / 593.53 | 31.73 / 594.23 | 3.38 / 11.01 | 457.39 |

**归档期间**。三次维护合并，计入分片、让行、发布和提交。样本数为每路批写的批次。各延迟列为 P95 / P99，单位 ms。

| 版本 | 批次 | 日志批写 | Span 批写 | 搜索 | 链路详情 | RSS MiB |
|---|---:|---:|---:|---:|---:|---:|
| 4.65 基线 | 90 | 333.89 / 429.47 | 334.25 / 429.64 | 89.99 / 273.62 | 43.29 / 155.34 | 450.25 |
| p2 | 87 | 492.77 / 845.69 | 493.09 / 845.06 | 101.75 / 322.14 | 49.86 / 203.50 | 429.88 |
| v2 | 80 | 97.03 / 207.24 | 96.86 / 207.37 | 138.31 / 325.36 | 47.47 / 160.75 | 456.05 |
| v3 | 80 | 65.73 / 115.17 | 80.85 / 115.09 | 175.66 / 325.44 | 38.04 / 155.52 | 457.39 |

**v3 每次归档**。每次 100 万行，时长单位 ms。两列 P95 依次为日志和 Span，恢复期为维护结束后 5 秒，每路各 50 批。

| 次序 | 总时长 | 导出 | 删除 | 发布 | 提交前让行 | 提交 | 每流批次 | 归档 P95 | 恢复期 P95 |
|---|---:|---:|---:|---:|---:|---:|---:|---:|---:|
| 1 | 2700 | 2337.73 | 1.65 | 36.91 | 52.64 | 199.60 | 27 | 62.08 / 62.15 | 13.23 / 13.28 |
| 2 | 2699 | 2304.06 | 1.97 | 44.37 | 74.24 | 197.67 | 27 | 66.22 / 98.76 | 21.07 / 23.15 |
| 3 | 2600 | 2231.17 | 1.80 | 31.65 | 71.51 | 196.88 | 26 | 63.88 / 63.95 | 18.33 / 18.36 |

- v3 两路各 6000 批，每秒实写日志 319.97 条、Span 319.97 条，启动 RSS 峰值 361.38 MiB，首页缓存命中 82.11%。队列峰值 6、最终 0，失败、拒绝及回滚均为 0。归档与后 5 秒合计每流 230 批，日志 P95 / P99 为 62.13 / 111.93 ms，Span 为 62.93 / 112.00 ms。最慢一次写入提交 3.11 秒，至少 1 秒的提交 4 次。全程最慢日志和 Span 批次分别为 3121.45 和 3121.82 ms。
- 验收通过。三次单独及合并的两路批写 P95 均低于 100 ms，采样 RSS 均低于 500 MiB。最接近门限的是第二次 Span 批写 98.76 ms。相对 4.65，全程日志和 Span 批写 P99 分别降低 9.33% 和 21.17%，归档期 P95 降低 80.31% 和 75.81%。归档提交仍需约 200 ms。v3 相比 v2 的归档期写入长尾更短，但全程日志批写 P99 高出 38.08 ms，存在波动。
- 查询影响。v3 全程日志搜索吞吐比 4.65 高 1.81%，链路详情 P95 为 3.38 ms，归档期间 124 次链路详情 P95 为 38.04 ms，低于基线 43.29 ms，仍明显高于全程。归档期日志搜索 P95 从 89.99 增至 175.66 ms，增加 95.20%。全程搜索 P95 相近。每轮只有三个小时分区实际迁移，总计约 8 秒，单次每流仅 26 至 27 个样本。以上是本机合成负载，不足以保证生产环境每个分区都达标。
- 持久性。对 `long`、`final`、`yield-full` 各在收集端退出后执行 `java -Xmx128m --class-path logs/tier6/duckdb.jar scripts/fixtures/VerifyLogMix.java logs/tier6/rich.duckdb 1797109200000 <本轮目录>`。三轮十个原始小时的冷热合并行数和九列聚合哈希均匹配，每轮 192000 条新日志 ID 唯一，24000 条新链路各有 8 个 Span。
- 中断恢复。执行 `bash logs/tier8/recover`，对中断的 `yield600` 原库与 WAL 做 SHA-256 后用 `cp -c` 克隆，在 `recovery-copy` 上执行 JDBC 恢复和检查点，再以只读方式重开。恢复出新增日志 97824 条，事件 ID 唯一且每批 32 条。新增链路 12228 条、Span 97824 条，每条链路 8 个不同 Span，原库与 WAL 的 SHA-256 均不变。中断时未留下逐批回执清单，未验证每条已应答记录都能恢复。
- 后续优先对归档时搜索排队和执行时间分开采样，检查分片扫描对日志读连接的影响。仍需跟踪启动后首次慢提交，扩大真实日志分布和多租户样本，验证更长时间与跨整点负载。

### 4.67 日志中心提交与 DuckDB-ML 离线验证

2026-12-13。日志中心、分层、压测和中英文 README 已在本地提交 `e8b79bc`。重新运行 `cargo fmt --check`、离线 release Clippy 和测试，61 项通过。使用 `bash scripts/package-rust.sh` 重新打包后，`cmp` 确认二进制与 4.66 的 v3 相同。重新运行 `check-application-logs.py`、`check-log-tiers.py`、`check-log-lifecycle.py` 均通过。

- **设计与代码**。新增[选型与回放记录](duckdb-ml-aiops.md)，在 `scripts/fixtures/` 下增加 `AiopsBaseline.java` 与 `AiopsRegistryCheck.java`。仅内存合成数据，未改收集端依赖、接口、部署或告警。
- **验证**。从主工程执行文档中的 `javac --release 17` 和 `java -Xmx64m` 命令，另以 `/usr/bin/time -l` 运行五对独立进程。手动下载方式签名检查失败，保留校验并改用 `INSTALL ml FROM community`，在两个全新试验缓存验证 DuckDB 2.0.1 加载 ml v0.2.3，复用缓存可运行。两种负载下原生分桶均检出 36 个异常分钟，分别误报 6 和 12 分钟。二次回归均检出 35 个，分别误报 11 和 9 分钟。
- **隔离与未完成项**。JDBC 两次新进程复测初始模型数均为 0，进程内第二个独立库能用第一个库的模型。以本次打包的 DuckDB 动态库通过 C 接口复测得到相同结果。下一步使用单租户脱敏聚合快照验证误报率、检测时延和联合资源开销。未做生产数据回放或在线告警端到端验收。

### 4.68 7072 智能异常检测 P0

2026-12-13。开发前执行 `git push origin main`，由 `c1363b0` 推至 `2a46df3`，以 `git ls-remote origin refs/heads/main` 核对。以下为其后的本地工作。

- **设计和实现**　更新设计、[使用说明与复测命令](production-ingest.md#adaptive-alerts)和中英文入口。Rust `anomalies.rs` 按服务、完整分钟和相近流量计算 P95 与错误率上限。查询走现有租户普通读通道。只在请求证据时加载链路样本与脱敏 SQL。两种自选告警沿用现有评估、去重、确认及恢复流程。未增加依赖、模型常驻进程、数据表或探针工作。仅内嵌 DuckDB 启用。
- **构建与回归**　主工程使用本机 DuckDB 动态库，执行 `cargo fmt --check`、`cargo clippy --release --locked --offline --all-targets --no-deps -- -D warnings`、`cargo test --release --locked --offline`（63 项通过，含不使用未来数据、缺测保持和正常恢复）、`bash scripts/package-rust.sh logs/p0/v4`。执行 `bash scripts/build.sh` 与 Java `mini.apm.agent.selftest.SelfTest` 通过。用 `mini.apm.collector.storage.JsonlMigrator` 向隔离库导入两次，首轮进程 46、链路 105、指标 18547、事件 46，次轮全部跳过，四份原文件 SHA-256 不变。
- **端到端**　`scripts/check-anomalies.py` 通过 HTTPS gzip 写入四服务带 JDBC 的链路，检查读取鉴权、跨租户无数据、非法参数、只读角色禁止写规则、样本链路和应用日志、事件上限、确认和去重。第一次测试把固定告警也算进了动态事件，已按指标分开断言。Chrome 1440×980 中文、390×844 英文通过分钟过滤、分页、链路和慢 SQL 下钻、日志、建规则、从告警回看、错误与空数据。最初根服务下拉框遗漏无进程登记的服务，最终用参与服务过滤，同时覆盖下游服务。
- **本机 7072**　确认 7072 和 4318 空闲，克隆备份两个租户的 DuckDB 后，用原 TLS、审计和分层配置启动 v4。两个租户的状态、图表、证据接口通过，检查时队列和失败写入均为 0。Chrome 登录后最近 30 分钟无 demo-order 流量。回看本机 18:35，得到 4 个链路样本、1 组 SQL，跳转应用日志显示 17 条。样本不足，未判定为正常。未向现有库注入测试流量或新增规则。

**合成回放**　每组 4 × 240 分钟，前 60 分钟预热。每项指标分别有 684 个正常服务分钟、36 个异常服务分钟，无跳过。正常错误概率 1.2%。常规异常为延迟增加 85 ms 或错误概率升至 25%，弱异常为增加 25 ms 或升至 10%。误报率分母为正常分钟，召回率分母为注入异常分钟。以随机种子 713 校准时，最初错误率误报 28/684，增加 3 个额外错误的噪声下限后再测。未用另两组调参。

| 种子与片段数 | P95 误报 / 召回 | 错误率误报 / 召回 |
| --- | --- | --- |
| 713，46566 | 0/684 · 36/36 | 0/684 · 35/36 |
| 8931，46551 | 0/684 · 36/36 | 0/684 · 36/36 |
| 2718，46610，弱异常 | 0/684 · 27/36 | 2/684 · 28/36 |

**查询对照**　`scripts/benchmark-anomalies.py` 以 25% 列表和 75% 详情执行 HTTPS 查询。两个租户，压测一个租户。关闭和开启各两轮，顺序为关、开、开、关。关闭组在 8 和 32 个 HTTP worker 下跑 32 并发都遇到 503，未重试或混入成功结果。将两组统一设为 64 个 worker 重跑，又按本机 16 个 worker 复测 8 并发。下表为各轮 QPS 和各轮 P95 的算术平均，RSS 是约 100 ms 采样所得组内最大值。32 并发使用 v3，之后只调整告警时间测试入口、证据样本的 Top N 查询和页面，8 并发复测使用最终 v4。

| 并发 / 每轮时长 | 动态规则和图表 | 成功链路查询 | QPS | 列表 P95 ms | 详情 P95 ms | 手动评估 P95 ms | 峰值 RSS MiB |
| --- | --- | ---: | ---: | ---: | ---: | ---: | ---: |
| 32 / 30 秒 | 关 | 85085 | 1417.09 | 34.16 | 29.51 | 90.51 | 233.94 |
| 32 / 30 秒 | 开 | 90132 | 1501.12 | 33.56 | 28.68 | 106.28 | 234.39 |
| 8 / 15 秒 | 关 | 33840 | 1127.51 | 17.36 | 10.63 | 74.69 | 234.84 |
| 8 / 15 秒 | 开 | 33707 | 1123.03 | 16.84 | 10.54 | 90.53 | 215.39 |

32 并发两轮图表 P95 为 27.14 和 33.52 ms。每轮手动评估仅 6 次或 3 次，P95 等于该轮最大值。开启时评估耗时增加约 16 ms，链路查询差异接近轮间波动。数据只覆盖一项服务的两条动态规则和短时间读负载，未测持续写入、归档、证据下钻压力或大量服务同时触发。后续需要脱敏真实标注流量，评估弱异常漏报、迟到数据与告警写事务停顿。

### 4.69 周期基线、弱异常、告警降噪和根因候选

2026-12-13。接续 4.68 的本地 P0。实现、参数和命令见[设计](design.md#7072-智能异常检测与离线评估边界)及[操作指南](production-ingest.md#adaptive-alerts)。保留内嵌 DuckDB，未增加常驻模型、表、定时任务或依赖。

- **实现**　在 `anomalies.rs` 中以相距 24 小时的四段时间范围比较同流量分钟，缺少三天历史则回退到一小时。SQL 对每个点只使用当时已有的历史分钟。连续弱变化降低上限，独立的触发和恢复条件控制 `alerts.rs`。根因候选按实例、SQL 指纹比较最近 10 分钟，使用脱敏 SQL，附带能打开的样本链路和日志入口。在单 HTML 的中英文视图显示候选、基线来源和告警判定。
- **验证**　执行 `cargo fmt --check`、`cargo clippy --release --locked --offline --all-targets --no-deps -- -D warnings`、`cargo test --release --locked --offline`，65 项通过。覆盖跨页一致、三天周期与回退、弱信号确认、单点抑制、缺测与连续恢复。用 `bash scripts/package-rust.sh logs/p1/v3` 打包。Java 离线 `bash scripts/build.sh` 与 SelfTest 通过，隔离库重跑两次 JsonlMigrator，首次导入 46/105/18547/46 行，第二次无新增，四份原文件 SHA-256 不变。
- **浏览器和接口**　Chrome 1440×980 中文与 390×844 英文实测候选数量、样本跳转、慢 SQL、应用日志、服务筛选、分页、规则创建、事件返回、空状态和错误状态。`check-anomalies.py` 验证 SQL 参数不出现在返回体、样本 Span 可定位、另一租户无候选、事件阈值快照、确认和去重。合成样本中实例平均耗时由 80.57 增至 148.29 ms，SQL 由 56.4 增至 103.81 ms。候选是相关性线索，不能凭排名自动判定根因。

**标注回放**　四服务每项 684 个正常分钟、36 个异常分钟，共 12 段故障。表中分钟误报为 FP / 684，分钟召回为 TP / 36。触发条件命中的故障段与正常分钟按两项指标分别列出，属于规则去重和静默前的离线评估。

| 种子 | 延迟误报 / 召回 | 错误率误报 / 召回 | 触发故障段，延迟 / 错误率 | 触发正常分钟，延迟 / 错误率 |
| --- | --- | --- | --- | --- |
| 8931 常规 | 0 / 36 | 0 / 36 | 12 / 12 | 0 / 0 |
| 2718 弱异常 | 0 / 31 | 2 / 28 | 12 / 12 | 0 / 0 |
| 98747 弱异常，最终留出 | 0 / 32 | 5 / 27 | 12 / 10 | 0 / 1 |

首版用前两个分钟中一次弱错误信号降低上限，种子 8931 和 2718 分别误报 9 和 16 个错误率分钟。随后收紧最低错误数，并要求一次超过常规上限或两次超过弱上限才降低错误率阈值。用 P0 v4 读取同一份 98747 回放库副本，延迟、错误率分别命中 24 和 22 个异常分钟，误报 0 和 4 个正常分钟。最终版弱异常召回提升，错误率多标出一个正常分钟，仍有两段弱错误率故障未达到触发条件。

**周期专项**　以 `--periodic` 对 P0 v4 和新版各运行一次。合成前三天同时段和当天的规律高峰，第四天从 10 分钟高峰中选 3 分钟注入延迟和错误率上升。30 个检测点中 20 个使用日周期。两项指标均由误报 7/27 降至 0/27，召回均为 3/3。该场景是确定性回归测试。

**混合压测**　P0 v4 和新版用同一份 1000 万应用日志、100 万单节点链路的独立副本。按操作指南的 `benchmark-log-search.py --aiops` 命令各跑 150 秒，32 个日志查询客户端，额外抽查链路详情，应用日志和 Span 各 10 批/秒、每批 32 条。两轮各补 6432 条带 JDBC 的检测样本、查询图表 75 次、加载证据和手动评估各 15 次。双租户配置，负载集中于默认租户，512 MB DuckDB 预算，4 线程，16 个 HTTP worker。首次尝试预热批量 256 条超过协议上限返回 400，拆成 64 条后两轮完成。

| 指标 | P0 | 新版 |
| --- | ---: | ---: |
| 日志成功查询数 / QPS | 131687 / 877.69 | 132708 / 884.48 |
| 日志搜索 P95 ms | 58.05 | 54.89 |
| 全程链路详情 P95 ms | 3.18 | 2.75 |
| 归档期间链路详情 P95 ms | 47.62 | 72.76 |
| 归档结束后链路详情 P95 ms | 2.65 | 2.78 |
| 归档期间日志批写 / Span 批写 P95 ms | 89.23 / 89.66 | 65.76 / 66.55 |
| 全程日志批写 / Span 批写 P99 ms | 167.20 / 167.05 | 197.03 / 210.43 |
| 图表 / 手动告警评估 P95 ms | 15.52 / 169.64 | 19.12 / 214.29 |
| 收集端采样峰值 RSS MiB | 455.02 | 441.50 |

两轮搜索全为 HTTP 200，自动归档 3 个小时共 300 万行，写队列峰值 6，结束为 0，写入失败、拒绝、回滚和归档失败均为 0。新版归档期间的 117 次链路抽查分三次维护，分别为 39、41、37 次，P95 各为 124.02、41.87、82.16 ms。第二次归档 Span 写入 P95 达到 114.12 ms，分小时仍有超出 100 ms 的情况。第一轮归档内记录到 174.90 ms 的审计写入峰值，未证实它导致了链路延迟。告警评估样本少，P95 即最大值。两组只各跑一轮，不能据此推断长期差异或生产误报率。

**本机验收与待办**　确认旧进程身份、无活动连接、队列为空和归档空闲后停止旧版，克隆备份两租户库，沿用原 TLS、审计和分层参数启动 7072、4318。两租户只读接口与 Chrome 登录验证通过，历史窗口有 4 个样本、1 组 SQL 和 17 条应用日志。未向现有库灌测试数据或创建动态规则。后续优先对归档与审计 I/O 逐请求计时，复测 P99 和多服务并发评估，使用真实标注数据校准弱错误率。

### 4.70 归档让行、审计 I/O 和跨服务根因候选

**设计与实现**　沿用内嵌 DuckDB、单审计线程和原生单页。小预算自动分层实例在开放读连接前执行一次检查点，批量请求从入队起最多等 5 ms 合批，仍服从更短的显式配置。每小时最多 12 个等时长分片，按上片导出与刷盘耗时、链路、写入和近期审计慢写调整片间等待。审计仅合并已就绪的同租户查询，每批最多 32 条，管理操作仍单独同步，失败时拒绝请求。状态接口拆分追加与同步，记录超过或达到 20 ms 的次数，压测脚本区分计时段增量与进程累计峰值。

异常中心按同租户 Trace ID 和 EXIT 到 ENTRY 的父子关系识别直接下游，对比所选分钟与前 10 分钟。支持沿调用边逐跳查看同一分钟的下游异常、样本 Span 和日志。排除本服务、数据库调用和不唯一的调用方标识。仅在请求证据时执行，不做全量拓扑预计算。延迟和错误增量用于排查排序，不能证明因果。

**未采用的尝试**　曾在 125 秒试跑中将常态检查点阈值提高至 8 MiB，出现 6.02 秒提交，日志和 Span 批写 P99 为 4974.33 和 4983.38 ms。恢复 4 MiB，保留归档事务的临时余量。该轮修改了多项参数，未单独证明阈值是唯一原因。

**混合压测**　在 `mini-apm/` 用 `scripts/benchmark-log-search.py`，参数同[生产指南](production-ingest.md)。使用 1000 万条应用日志和 100 万条单节点链路的独立副本，启用 `--aiops --application --segmented --span-writes --large-vocabulary --unique-misses --clients 32 --duckdb-mb 512`。32 路日志检索之外另有链路抽查、检测查询和两条固定速率写入流，每流每秒 10 批，每批 32 条。两租户均分引擎预算，负载集中在默认租户。写入延迟包含计划到发出的等待。分盘长测用 `--fixed-seconds 600 --tier-interval 145 --audit-dir`，审计写入内置盘独立临时目录，热库和归档位于外置盘。随后只拆分了审计和慢链路让行计数，以最终构建补跑 `--fixed-seconds 150 --tier-interval 32`，审计与数据库同盘。两轮均检查 `--max-archive-write-p95-ms 100 --max-rss-mib 500`。

| 指标 | 4.69 同盘 150 秒 | 本版同盘 150 秒 | 本版分盘 600 秒 |
| --- | ---: | ---: | ---: |
| 成功搜索数 / QPS | 132708 / 884.48 | 139335 / 928.76 | 560694 / 934.4 |
| 搜索 P95 ms | 54.89 | 52.65 | 52.89 |
| 全程链路详情 P95 ms | 2.75 | 3.0 | 2.7 |
| 归档期链路样本数 / P95 ms | 117 / 72.76 | 177 / 37.45 | 180 / 27.18 |
| 归档期日志 / Span 批写 P95 ms | 65.76 / 66.55 | 68.9 / 68.98 | 70.86 / 70.94 |
| 全程日志 / Span 批写 P99 ms | 197.03 / 210.43 | 196.17 / 196.22 | 266.61 / 266.66 |
| 审计排队 / 写入累计最大值 ms | 174.85 / 174.90 | 123.73 / 125.03 | 109.96 / 114.06 |
| 收集端峰值 RSS MiB | 441.5 | 450.77 | 459.16 |

长测两路各写 6000 批，实际各 319.97 条/秒，成功搜索全部返回 200，链路详情 10408 次。检测图表查询 300 次，证据与手动评估各 60 次。三轮各归档 100 万行，分别耗时 3.61、3.80 和 3.70 秒，链路 P95 依次为 24.89、23.81 和 30.12 ms，单轮最差批写 P95 为 71.42 ms。队列峰值 8，结束为 0，无拒绝、失败、回滚或归档失败。启动采样 RSS 峰值 361.64 MiB。RSS 只统计收集端进程，含 DuckDB，不含压测客户端，采样低于 500 MiB 不保证其他流量也满足。

长测归档期日志和 Span 批写 P99 为 120.18 和 120.02 ms，两次维护之间为 312.69 和 312.79 ms。第 7 分钟日志写入 P99 达 1319.75 ms，全程最慢批次约 1.87 秒。累计提交峰值 4.98 秒发生在预热，其后计时段 6043 次提交中仍有 86 次达到 20 ms。分盘计时段 575901 次审计追加中 5 次达到 20 ms，120 次同步均低于 20 ms，进程累计追加和同步最大值为 114.06 和 15.03 ms。逐行校验 577118 条 JSONL，577056 个完成请求 ID 唯一，62 个管理意图均配对。额外状态读取也会产生日志，计时段和全文件计数口径不同。

同盘对照的三轮链路 P95 为 18.71、35.08 和 74.49 ms，最大单轮批写 P95 为 76.59 ms。三轮维护总时长由上版 7.93 增至 11.19 秒。计时段 30 次审计同步中 20 次达到 20 ms，进程累计同步峰值 125.01 ms。同盘全程日志批写 P99 近乎持平，Span 批写 P99 降低约 6.8%，但全程链路 P95 和常规批写 P95 略有升高。两次新测试均通过既定的批写 P95 和采样内存门限。每种配置只跑过一轮，检测预填样本随窗口变化，分盘长测的差异还受到运行时长与归档间隔影响，不能把提升全部归因于代码或磁盘。

**构建与功能验收**　执行 `bash scripts/package-rust.sh`、`cargo fmt --check`、`cargo clippy --release --locked --offline --all-targets --no-deps -- -D warnings` 和 `cargo test --release --locked --offline`。Rust 66 项通过。运行 `python3 scripts/check-anomalies.py --cross-service`，480 条合成链路验证 gateway → checkout → inventory、无关服务排除、重放、租户隔离及下游 Span 与日志关联。Chrome 1440×980 中文和 390×844 英文验证同分钟逐跳下钻、链路、应用日志、筛选、翻页、错误和空态，另测慢 SQL 和创建规则。执行 `check-trace-batch.py`、`check-application-logs.py`、`check-log-lifecycle.py`，隔离、重复写入、回滚、恢复、迟到、保留与外部刷新检查通过。

`bash scripts/build.sh` 离线构建和 `mini.apm.agent.selftest.SelfTest` 通过。运行两遍 `JsonlMigrator`，进程、链路、指标、事件首次各导入 46、105、18547、46 条，第二遍全部跳过，四个原文件 SHA-256 未变。隔离演示环境真实请求 Node → Java → Java 和 Python → Java → Java 各 8 个 Span，服务分布均为 2 / 3 / 3，两个 JDBC、跨服务 EXIT 父节点和调用时间顺序通过。压测后用 `scripts/fixtures/VerifyLogMix.java` 只读核对冷热十小时计数、哈希、事件去重和链路完整性，长测新增 192000 条应用日志和 24000 条完整链路共 192000 个 Span。

**本机和后续**　核对原进程身份、无连接、队列为空且归档空闲，停止后克隆备份两个租户的数据库，沿用原 TLS、审计路径和分层配置启动 7072、4318。两个租户只读查询和 Chrome 登录通过。最近半小时没有 demo-order 样本，历史窗口可打开 4 条链路、慢 SQL 和 17 条应用日志。跨服务候选在独立回放库验证，没有向现有库注入测试数据。下一步用相同 600 秒负载多次交替同盘与分盘，记录慢提交与检查点时间线，重点排查非归档时段的秒级停顿。

### 4.71 后台检查点、持续写入长尾与跨服务故障传播

2026-12-13 至 12-14，本机回环 HTTPS 隔离验收。

**设计与实现**　沿用小预算内嵌 DuckDB 的 4 MiB 初始自动检查点。启用自动分层且单租户预算为 192 至 384 MB 时，在首次观察到 WAL 回落或准备大批删除后，改用 32 MiB 自动阈值兜底。每 997 ms 尝试用已有维护连接和互斥锁检查 WAL，达到 20 MiB 且未观察到遥测事务执行时尝试普通 CHECKPOINT。归档占用维护锁时跳过。不增加数据库连接或专用线程，不改变 WAL、审计同步和提交后确认。状态增加后台检查点计时、失败数及 WAL 最近采样。小于 192 MB 的自动分层保留原来的动态阈值，Quack 不启用新调度。

异常中心的分钟证据按失败链路沿调用方与被调用方分别遍历，去重服务、实例、服务对和 Trace ID，提供跳转到服务及样本 Span 的入口。每次最多取 128 个失败片段、4096 个入口与出口，展示前 12 条关系。只保留上下游入口及关联出口都报错的边。共同报错是排障线索，不保证因果关系或全部影响范围。没有持久化图、后台拓扑扫描或新增依赖。

**试验过程**　首次用 2 MiB 主动检查点试跑 130 秒，后台执行期间写行仍要等待，日志 / Span 批写 P99 为 206.88 / 206.83 ms。第二次保留首个短 WAL 周期后，试用 16 MiB 主动和 24 MiB 常态兜底，160 秒 P99 为 63.43 / 63.37 ms。正式长测为百万行归档删除及同时写入多留余量，使用上面的 20 / 32 MiB 方案。首次启动第二次试验时本地 Bash 空数组检查失败，修正本地包装脚本后重新执行。各次短测均不计入下表。

**压测命令**　在 `mini-apm/` 使用 `bash scripts/package-rust.sh` 构建一次 release，每轮用全新的输出目录和同一份已关闭的 1000 万日志、100 万单节点链路副本。用 `python3 scripts/benchmark-log-search.py` 加 `--binary`、`--fixture`、`--tier-start-ms 1797109200000`、`--output` 及下列参数。同盘与分盘交替各两轮，顺序执行。分盘额外指定 `--audit-dir` 指向内置盘全新临时目录，热库和 Parquet 始终位于外置盘。检查文件系统设备号。为避免跨整点增加第四个归档小时，间隔统一设为 165 秒。

```text
--application --hours 10 --window 10 --clients 32 --segmented --span-writes
--large-vocabulary --hint-hours 12 --unique-misses --fixed-seconds 600
--batch-hz 10 --tier-interval 165 --aiops --duckdb-mb 512 --duckdb-threads 4
--max-write-p99-ms 100 --max-archive-write-p95-ms 100 --max-rss-mib 500
```

双租户均分引擎预算，默认租户承压。32 路应用日志搜索外，分别执行链路详情抽查、检测图表与证据查询、告警评估、两路定速写入。每流每秒 10 批，每批 32 条日志或 4 条各 8 个 Span 的链路，延迟从计划发出到收到回执。以下耗时单位为 ms，RSS 仅为收集端进程采样峰值，包含内嵌 DuckDB，不含客户端。

| 轮次 | 搜索 QPS | 搜索 P95 | 链路 P95 全程 / 归档 | 日志 / Span 全程 P99 | 归档批写 P95 日志 / Span | 最慢单批 | RSS MiB |
| --- | ---: | ---: | ---: | ---: | ---: | ---: | ---: |
| 同盘 1 | 892.45 | 56.57 | 2.69 / 33.81 | 56.15 / 56.21 | 69.17 / 69.24 | 1247.68 | 458.91 |
| 分盘 1 | 873.88 | 57.48 | 2.62 / 40.81 | 63.65 / 63.73 | 68.43 / 68.51 | 1210.26 | 462.17 |
| 同盘 2 | 891.59 | 56.47 | 2.71 / 33.54 | 56.32 / 56.26 | 68.62 / 68.56 | 1251.58 | 455.98 |
| 分盘 2 | 889.91 | 56.49 | 2.67 / 30.20 | 65.53 / 65.61 | 66.48 / 66.54 | 1288.83 | 458.0 |

| 轮次 | 搜索成功数 | 归档期链路数 | 归档期 P99 日志 / Span | 后台检查点耗时 | 进程审计追加 / 同步最大耗时 |
| --- | ---: | ---: | ---: | --- | ---: |
| 同盘 1 | 535511 | 175 | 122.81 / 122.88 | 605.5, 663.7, 578.9, 1304.8, 431.4 | 204.22 / 105.69 |
| 分盘 1 | 524372 | 174 | 118.82 / 118.90 | 679.1, 425.0, 1265.6, 589.3, 583.1 | 5.76 / 10.98 |
| 同盘 2 | 534991 | 173 | 125.09 / 125.15 | 767.0, 449.6, 1311.3, 577.9, 433.5 | 110.56 / 95.09 |
| 分盘 2 | 533983 | 178 | 123.89 / 123.96 | 686.5, 444.5, 1308.6, 608.7, 416.8 | 4.28 / 10.9 |

<details>
<summary>逐分钟 P99，日志 / Span 批写，单位 ms</summary>

| 分钟 | 同盘 1 | 分盘 1 | 同盘 2 | 分盘 2 |
| --- | ---: | ---: | ---: | ---: |
| 1 | 23.91 / 23.90 | 24.36 / 24.42 | 23.09 / 23.16 | 115.95 / 116.01 |
| 2 | 27.66 / 27.77 | 86.58 / 86.90 | 155.00 / 155.15 | 24.44 / 25.04 |
| 3 | 58.06 / 57.84 | 60.24 / 60.29 | 56.03 / 56.11 | 61.57 / 61.65 |
| 4 | 38.56 / 38.63 | 19.67 / 19.73 | 23.78 / 27.37 | 24.20 / 24.13 |
| 5 | 25.55 / 25.22 | 19.01 / 19.34 | 25.00 / 24.96 | 23.74 / 24.17 |
| 6 | 95.16 / 95.12 | 669.69 / 670.01 | 697.88 / 700.55 | 704.80 / 705.47 |
| 7 | 38.48 / 39.35 | 25.39 / 25.46 | 25.67 / 25.71 | 25.23 / 25.46 |
| 8 | 694.34 / 697.23 | 81.74 / 81.81 | 26.02 / 26.18 | 25.89 / 27.17 |
| 9 | 67.59 / 67.68 | 92.56 / 92.70 | 68.78 / 68.84 | 65.53 / 65.61 |
| 10 | 25.77 / 25.72 | 55.80 / 55.89 | 25.41 / 25.47 | 24.22 / 24.28 |

</details>

**判定和边界**　四轮全程两路写入 P99 均低于 100 ms，采样 RSS 均低于 500 MiB。共 2128857 次成功搜索，全部返回 200。每轮每路各 6000 批，写队列峰值均为 8，结束为 0，无写入失败、拒绝、回滚、归档失败或后台检查点失败。每轮三次归档共 300 万行，四轮的 12 次单次归档中，最高批写 P95 为 70.41 ms。分盘两轮的 240 次审计同步均低于 20 ms，同盘两轮有 113 次达到 20 ms。逐行读取四份审计文件的 2194291 条 JSONL，检查请求完成 ID 唯一、管理意图配对、路由不带查询参数。

与 4.70 分盘 600 秒相比，分盘全程写入 P99 从约 267 ms 降至 64 至 66 ms，但日志搜索从 934.40 降至 873.88 和 889.91 次/秒，归档期链路 P95 从 27.18 升至 40.81 和 30.20 ms。归档间隔、证据查询和运行时间不同，不据此推断单一优化的贡献。分盘降低了本次审计同步等待，未观察到遥测写入 P99 同步改善。

使用 `scripts/fixtures/VerifyLogMix.java` 关库后逐轮只读核对 10 个小时分区的冷热行数和哈希、事件去重和链路完整性，四轮均通过。每轮新增 192000 条应用日志，24000 条完整链路，共 192000 个 Span。

预热仍有 4.96 至 5.01 秒的提交，发生在计时段首次检测查询前。全程 P99 通过不代表每分钟都达到目标。归档区间单独计算的批写 P99 仍为 118.82 至 125.15 ms。每轮 5 次后台检查点，单次最长约 1.31 秒，检查点所在分钟有批写 P99 超过 600 ms 的情况。下一步优先研究首个 WAL 周期和高耗时检查点期间的写行阻塞，用逐分钟和归档窗口 P99 做额外验收，避免长期指标掩盖短时停顿。

**功能与恢复**　执行 `cargo fmt --check`、`cargo clippy --release --locked --offline --all-targets --no-deps -- -D warnings` 和 `cargo test --release --locked --offline`，Rust 68 项通过。用 `python3 scripts/check-anomalies.py --cross-service` 验证 480 条合成链路。选定故障分钟的 8 条失败链路均定位到 gateway → checkout → inventory，去重后 3 服务、3 实例，排除无关服务和另一租户。Chrome 1440×980 中文与 390×844 英文验证影响范围、样本 Span、下游服务、日志、筛选、翻页、错误和空状态、创建规则。运行 `check-trace-batch.py`、`check-application-logs.py`、`check-log-lifecycle.py` 和 `check-log-tiers.py`，重复写入、回滚、重启、冷热检索、外部刷新、迟到合并和过期通过。压测门限回放覆盖任一路缺样本、等于或高于限值均失败。

`python3 scripts/check-checkpoint-recovery.py` 首次试跑用绝对文件大小误判 WAL 已轮换，等待稳态超时。改为检测文件实际回落后在两个新目录分别通过。每次后台检查点后再写入一批，收到成功回执后强制结束该测试进程。复制数据库和未清空的 WAL，在新进程恢复 11808 条应用日志，重发尾批计数不增加，另一租户为 0。

`bash scripts/build.sh` 离线构建及 Java SelfTest 通过。两次运行 `JsonlMigrator`，进程 / 链路 / 指标 / 事件首次导入 46 / 105 / 18547 / 46 条，第二次全部跳过，原文件 SHA-256 核对通过。真实 Node 和 Python 请求各经订单和库存两个 Java 服务，均为 8 个 Span，服务分布 2 / 3 / 3，JDBC、出口父节点及时间顺序通过。

**本机**　确认原进程、无活动连接、队列为空且维护空闲后停机，克隆备份两个租户库，沿用原证书、审计与归档配置更新 7072、4318。双租户证据接口含 `impact`，Chrome 登录和历史窗口 4 条链路、慢 SQL 与 17 条应用日志可访问。近期没有 demo-order 样本，现有归档模式为只读，主动检查点和故障传播样本用隔离环境验收。没有向本机已有库注入压测或异常数据。

### 4.72 后台检查点行组合并与分窗口写入验收（2026-12-15）

**设计与代码**　沿用 4.71 的 4 / 20 / 32 MiB WAL 策略。自动分层且单租户内嵌预算为 192 至 384 MB 时，后台检查点新增空队列判断。连续写入期间短暂推迟行组合并，最多连续 7 次成功的后台检查点，详细边界见 11.7.17。没有增加线程、依赖、提前确认写入或关闭 WAL。完整状态新增租户内有界的写行、提交、后台检查点明细，分别最多 64 条，每条仅记录结束时间和耗时。轻量状态保留聚合值。压测脚本增加预热时间及计数、检查点重叠样本和两个可选的分窗口 P99 门限。用合成样本和 4.71 的两份同盘结果回放，验证无样本、等于限值、末段不足一分钟、边界时刻及预热负偏移。

**未采用的试验**　首次 155 秒试验缩短启动轮询间隔，预热仍有 5020 ms 的提交。第二次 146 秒试验在大库前几批已确认写入的空档执行小检查点。预热最长提交降到 610 ms，计时段两次后台检查点却耗时 2186 和 2287 ms，全程日志 / Span 写入 P99 为 1732.75 / 1733.83 ms，验收失败。第二次短测尾段还与构建重叠，短测均不用于正式对照。两种预热策略均已撤回。

**构建与复测**　在 `mini-apm/collector-rust` 运行 `cargo fmt --check`、`cargo clippy --release --locked --offline --all-targets --no-deps -- -D warnings`、`cargo test --release --locked --offline`，70 项通过。在 `mini-apm/` 运行 `bash scripts/package-rust.sh logs/p4/v1`。用 4.71 相同的只读夹具、启动参数和同盘设置，新跑一轮，结果在本机 `logs/p4/long/result.json`。脚本使用独立端口和新目录，日志与 Span 每路每秒 10 批，每批 32 行，写延迟从计划发送算至收到响应。

```bash
python3 scripts/benchmark-log-search.py --binary logs/p4/v1/mini-apm-collector \
  --fixture logs/tier6/rich.duckdb --tier-start-ms 1797109200000 --output logs/p4/long \
  --application --hours 10 --window 10 --clients 32 --segmented --span-writes \
  --large-vocabulary --hint-hours 12 --unique-misses --fixed-seconds 600 \
  --tier-interval 165 --aiops --duckdb-mb 512 --max-archive-write-p95-ms 100 \
  --max-rss-mib 500 --max-write-p99-ms 100
```

| 同盘，单位 ms，写入按日志 / Span 排列 | 4.71 同盘两轮 | 本轮 |
| --- | --- | --- |
| 全程写入 P99 | 56.15 / 56.21，56.32 / 56.26 | 48.05 / 48.11 |
| 最慢一分钟写入 P99 | 694.34 / 697.23，697.88 / 700.55 | 82.26 / 82.34 |
| 归档窗口写入 P95 | 69.17 / 69.24，68.62 / 68.56 | 70.40 / 70.49 |
| 归档窗口写入 P99 | 122.81 / 122.88，125.09 / 125.15 | 124.25 / 124.31 |
| 最长后台检查点 | 1304.8，1311.3 | 582.6 |
| 日志搜索每秒 / P95 | 892.45 / 56.57，891.59 / 56.47 | 811.77 / 64.61 |
| 链路 P95 全程 / 归档 | 2.69 / 33.81，2.71 / 33.54 | 3.82 / 39.84 |
| Collector 采样 RSS 峰值 MiB | 458.91，455.98 | 457.84 |

600.044 秒共 487095 次成功搜索，固定速率两路各 6000 批，队列峰值 6，结束为 0，写入失败、回滚、拒绝、归档及检查点失败均为 0。5 次后台检查点分别耗时 582.59、488.44、535.37、573.05、475.12 ms，每次覆盖每路 5 至 6 个计划写入，最慢单批仍为 563.08 / 562.78 ms。预热耗时 12.91 秒，含一次 5.05 秒的提交，未计入 600 秒。三次百万行归档提交分别耗时 199.69、200.22、205.53 ms。用本轮报告调用 `check_limits` 回放额外门限，`--max-minute-write-p99-ms 100` 通过，`--max-archive-write-p99-ms 100` 两路均失败（各 115 批）。同盘审计同步 120 次中有 70 次达到 20 ms。对照来自不同日期，本轮搜索吞吐低约 9%，链路及搜索 P95 上升。单轮无法排除机器负载和磁盘差异。

**端到端与恢复**　对隔离构建运行 `python3 scripts/check-checkpoint-recovery.py`，验证后台检查点后的强制退出、WAL 恢复 11808 条日志、尾批重复提交与租户隔离，并检查完整状态明细字段、轻量状态省略明细、重启清空。使用 `--cycles 8` 复测，连续暂缓计数从 1 升至 7，第 8 次回到 0，随后强制退出并恢复 79680 条日志，重发与隔离通过。另运行 `check-trace-batch.py`、`check-application-logs.py`、`check-log-lifecycle.py` 和 `check-log-tiers.py`，全部通过。用 `scripts/fixtures/VerifyLogMix.java` 关库后只读比对十个小时的冷热行数与哈希，新增 192000 条日志无重号，24000 条压测链路均为 8 个 Span。逐行检查 503709 条审计记录，503647 个完成请求 ID 唯一，62 次管理意图有配对记录，路由无查询参数。

`bash scripts/build.sh` 离线构建与 Java SelfTest 通过，向隔离库两次运行 `JsonlMigrator`，进程、链路、指标、事件首次导入 46、105、18547、46 条，再次全部跳过，原文件 SHA-256 一致。独立收集端接收真实 Node → Java → Java 和 Python → Java → Java 请求，分别得到 8 个 Span，分布 2 / 3 / 3，核对了 JDBC 归属、出口父节点和跨服务时间顺序。未替换 7072 或向原有库写入测试数据。

**下一步**　同机交替复测以区分主机波动和代码开销。重点观察恢复合并的检查点、磁盘增长和搜索性能，继续定位首个 WAL 周期的长提交和整小时归档删除的提交停顿。每分钟 P99 达标不能保证单批延迟，也不能外推到归档窗口。

### 4.73 分段清理归档热行与迟到写入验证（2026-12-15）

**设计与代码**　4.72 的同盘长测中，单次百万行删除提交耗时约 200 ms。此次修改 `collector-rust/src/log_tiering.rs`，保留整小时导出快照和一次清单发布，对有持续写入且开启让行的 192 至 384 MB 托管租户，将大分区的热表清理按时间范围最多拆为 8 个事务。仍在持久发布后才提交删除。各段不使用跨事务 rowid，后续事务先在删除快照中检查是否有迟到行，发生变化时暂缓该段。检查和删除之间并发追加的记录由快照隔离保留。该算法依赖托管热表在维护锁之外只追加，详见设计 11.7.13 和 11.7.17。

**构建与测试**　离线运行 `cargo fmt --check`、`cargo clippy --release --locked --offline --all-targets --no-deps -- -D warnings`、`cargo test --release --locked --offline`，71 项通过。新用例在 90 万行表验证分界点、后续事务的迟到保护和同一事务快照内的并发追加。使用 `bash scripts/package-rust.sh logs/p5/v1` 生成独立测试包。在 `mini-apm/` 执行以下命令，压测与已有服务、原始数据分离。

```bash
bin=logs/p5/v1/mini-apm-collector
python3 scripts/check-log-lifecycle.py --binary "$bin" --output logs/p5/v1-merge --split-cleanup
python3 scripts/benchmark-log-search.py --binary "$bin" --fixture logs/tier6/rich.duckdb \
  --tier-start-ms 1797109200000 --output logs/p5/long --application --hours 10 --window 10 \
  --clients 32 --segmented --span-writes --large-vocabulary --hint-hours 12 --unique-misses \
  --fixed-seconds 600 --tier-interval 165 --aiops --duckdb-mb 512 --max-archive-write-p95-ms 100 \
  --max-rss-mib 500 --max-write-p99-ms 100 --max-archive-write-p99-ms 100 --max-minute-write-p99-ms 100
```

**多事务恢复**　用 `ApplicationLogSeed.java` 生成 100 万行，导出开始后经 HTTPS 写入首、尾两段各一条迟到日志。实际提交 2 个删除事务，第三段原有 333334 行保留至次轮。在冷热重叠时强制结束测试进程，重启后覆盖样本只出现一次，下一轮合并后热表为 0、冷库 1000002 行，两条迟到日志 ID 均可查询且另一租户不可见。

**同盘混合压测**　先跑 152 秒、归档间隔 40 秒的试验，归档期间日志 / Span 写入 P99 为 67.34 / 67.42 ms，RSS 峰值 444.25 MiB。正式长测沿用 4.72 的同一千万行日志、百万条链路夹具、32 个搜索客户端、两路各 10 批/秒的固定速率写入，以及链路抽查和 AIOps 查询评估。每批 32 行，延迟从计划发送算到收到响应。本次启用了全程、逐分钟和合并归档窗口的 P99 门限，均通过。

| 同盘 600 秒，延迟单位 ms，日志 / Span | 4.72 | 本轮 |
| --- | --- | --- |
| 全程写入 P99 | 48.05 / 48.11 | 47.34 / 47.43 |
| 最慢一分钟写入 P99 | 82.26 / 82.34 | 76.45 / 76.41 |
| 归档期写入 P95 | 70.40 / 70.49 | 65.72 / 66.12 |
| 归档期写入 P99 | 124.25 / 124.31 | 74.08 / 74.16 |
| 搜索每秒 / P95 | 811.77 / 64.61 | 840.04 / 60.97 |
| 链路 P95 全程 / 归档 | 3.82 / 39.84 | 3.38 / 41.98 |
| Collector 采样 RSS 峰值 MiB | 457.84 | 470.66 |

| 百万行归档 | 提交数 | 提交总计 / 单次峰值 ms | 每路写入批数 | 日志 / Span P99 ms | 链路 P95 ms |
| --- | ---: | --- | ---: | --- | ---: |
| 第一次 | 3 | 209.84 / 72.51 | 37 | 72.96 / 72.78 | 22.60 |
| 第二次 | 3 | 202.28 / 67.95 | 37 | 65.98 / 71.80 | 44.54 |
| 第三次 | 3 | 220.18 / 78.50 | 43 | 79.19 / 79.27 | 50.30 |

600.038 秒内搜索 504055 次，全部 HTTP 200，首页复用率 81.90%。日志和 Span 各 6000 批，队列峰值 6，结束为 0，写入失败、拒绝、回滚、归档及检查点失败均为 0。三次归档期间共 117 批/路，计入归档结束后 5 秒恢复期合计 267 批/路，后者 P99 为 72.96 / 72.78 ms。单次归档样本较少，P99 等于该窗口最大值。第三次最慢单文件同步 172.94 ms，链路 P95 也最高，尚未确认二者的因果关系。

**完整性与回归**　关库后以 `scripts/fixtures/VerifyLogMix.java` 只读核对 10 个小时的冷热行数和哈希、192000 条新增日志唯一性、24000 条新链路及其 192000 个 Span，全部通过。检查审计 JSONL 520728 行，完成请求 ID 共 520666 个且唯一，62 次管理意图均配对。运行 `check-checkpoint-recovery.py`、`check-trace-batch.py`、`check-application-logs.py`、`check-log-lifecycle.py` 与 `check-log-tiers.py` 通过，包括强制退出恢复 11808 条日志、重试去重、回滚、租户隔离、迟到合并、过期与外部刷新。`bash scripts/build.sh` 离线构建与 Java SelfTest 通过。向新库两次运行 `JsonlMigrator`，进程 / 链路 / 指标 / 事件首次导入 46 / 105 / 18547 / 46，第二次全部跳过，四份原 JSONL 的 SHA-256 不变。隔离实例接收真实 Node 和 Python 经两个 Java 服务的请求，各 8 个 Span（2 / 3 / 3），JDBC、跨服务出口父节点及时间顺序核对通过。

**边界及下一步**　这一轮仅测同盘，未替换 7072。与 4.72 相比归档期 P99 下降约 40%，但总提交时间没有缩短，归档期链路 P95 增加 2.14 ms，RSS 增加 12.82 MiB。单轮结果无法排除主机负载波动。预热仍有约 4.99 秒的提交，正式负载最慢单批为 585.42 / 585.72 ms。下一步优先分析文件同步、发布锁与链路查询的时间重叠，再复测时间分布倾斜、持续迟到和跨多轮检查点的空间开销。相同时间戳不能拆分，持续迟到时可能反复合并同一分区。

### 4.74 按租户复用链路详情与混合 ID 验收（2026-12-15）

**设计与实现**　新增 `collector-rust/src/trace_cache.rs`，在 `main.rs` 的内嵌链路详情接口复用成功响应的字节。在 `writer.rs` 中对同一 Trace ID 的新增片段、进程语言变化和清理操作执行失效，版本检查阻止旧查询回填。每租户默认 1 MiB 正文预算，单条最多 64 KiB、最多 256 条，优先淘汰最久未访问的条目。每次命中重置 10 秒空闲时间。无后台线程或新增依赖，原有鉴权、查询准入及请求审计保留。配置与限制见设计 11.7.14 和生产上报文档。Quack 不启用。

**构建与回归**　在 `mini-apm/` 运行 `bash scripts/package-rust.sh logs/p6/v2`，在 `collector-rust/` 运行 `cargo fmt --check`、`cargo clippy --release --locked --offline --all-targets --no-deps -- -D warnings`、`cargo test --release --locked --offline`。最终版本 74 项测试通过。执行 `python3 scripts/check-trace-batch.py --binary logs/p6/v2/mini-apm-collector --output logs/p6/trace-final`，验证命中、同 ID 跨租户不同结果、迟到子链路、语言变更、删除后 404、权限及逐次审计。本地 `python3 logs/p6/otlp-fragments.py` 直接提交 OTLP/HTTP JSON，缓存根节点后补发子节点，读到两个 Span。默认 Python 没有 OpenTelemetry SDK，未在此轮运行完整 SDK 用例。

**方法**　原压测以同一日志页的链路循环抽查。为避免仅观察缓存命中，在 `scripts/benchmark-log-search.py` 增加 `--mixed-trace-ids`，交替读取重复 ID 和按互质步长从百万条夹具中取出的不同 ID。下列三轮使用同一千万条应用日志、百万条链路夹具，同盘 HTTPS，32 路搜索、两路 10 批/秒、每批 32 行，归档 3 次，每次 100 万行，增加异常检测流量。每轮使用独立目录。关闭缓存改用 `--trace-cache-kib 0`。固定过期是中间实验版本，最终版本采用滑动过期。最终版命令如下。

```bash
python3 scripts/benchmark-log-search.py --binary logs/p6/v2/mini-apm-collector \
  --fixture logs/tier6/rich.duckdb --tier-start-ms 1797109200000 --output logs/p6/sliding \
  --application --hours 10 --window 10 --clients 32 --segmented --span-writes \
  --large-vocabulary --hint-hours 12 --unique-misses --fixed-seconds 152 --tier-interval 40 \
  --aiops --mixed-trace-ids --trace-cache-kib 1024 --duckdb-mb 512 --max-rss-mib 500 \
  --max-archive-write-p95-ms 100 --max-write-p99-ms 100 --max-archive-write-p99-ms 100 \
  --max-minute-write-p99-ms 100
```

| 152 秒同盘，延迟单位 ms | 关闭 | 固定 10 秒 | 空闲 10 秒 |
| --- | ---: | ---: | ---: |
| 详情命中率（含不同 ID） | 关闭 | 23.9% | 48.1% |
| 全程 / 归档详情 P95 | 7.09 / 46.92 | 5.18 / 32.46 | 2.92 / 21.55 |
| 归档重复 ID / 不同 ID P95 | 46.89 / 47.73 | 32.46 / 38.91 | 0.97 / 30.26 |
| 搜索每秒 / 搜索 P95 | 711.17 / 76.95 | 721.12 / 86.01 | 851.66 / 58.69 |
| 日志 / Span 全程写入 P99 | 136.30 / 136.38 | 61.91 / 62.02 | 62.02 / 62.10 |
| 日志 / Span 归档写入 P99 | 64.96 / 69.50 | 70.23 / 69.68 | 64.72 / 64.79 |
| Collector 采样 RSS 峰值 MiB | 485.00 | 459.00 | 457.77 |

最终版 129471 次搜索全部 HTTP 200。详情各组 1371 次，归档期间各 97 次。命中 1320 次，未命中 1422 次，结束时 256 条响应正文共 162123 字节。归档期间重复组 P99 仍有 126.49 ms。两路最慢分钟写入 P99 为 63.96 / 64.03 ms，最慢单批 485.73 / 485.93 ms。写队列峰值 6，结束 0，无拒绝、回滚、写失败、归档或检查点失败。

**一致性**　对三份完整报告执行审计逐行检查和 `scripts/fixtures/VerifyLogMix.java` 只读核验，10 个小时分区的冷热行数和哈希均一致。每轮新增 48640 条日志无重号、6080 条新链路各 8 个 Span。`bash scripts/build.sh` 离线构建、Java SelfTest 和两次 `JsonlMigrator` 通过，进程 / 链路 / 指标 / 事件首次导入 46 / 105 / 18547 / 46 条，第二次全部跳过，四份 JSONL 的 SHA-256 一致。真实 Node、Python 经两个 Java 服务的请求各得到 8 个 Span，分布均为 2 / 3 / 3，核对了 JDBC 归属、出口父节点和时间顺序。仅运行隔离实例，未替换 7072。

**未通过与边界**　关闭缓存的对照组在第 36 至 39 秒出现一串超过 100 ms 的提交，未通过全程及逐分钟写入门限。固定过期组的本地包装脚本因执行中修改，压测结束后额外执行了参数，返回 127，已用完整报告回放门限通过。三组均为顺序单次采样，无法把磁盘波动或全部性能差异归因于缓存。另一次 600 秒测试在最后进度 152163 次搜索后中断，没有完整报告，未计入表格。此轮测试 ID 分布也不同于 4.73。

**启动停顿**　在三个独立数据库副本上，前 4096 条记录按 128、256、512 条安排检查点，再执行两个 4096 条批次，以 `python3 logs/p6/step.py` 测得最长检查点分别为 2.63、2.52、3.47 秒，累计检查点耗时 17.50、15.32、10.24 秒。没有采用这一做法。完整 152 秒滑动过期组预热提交峰值 5.67 秒，中断长测预热曾达 7.24 秒，尚未解决。下一步分离索引写入、文件同步与读阻塞的计时，再做交替长测，重点看不同 ID 的归档延迟与极慢批次。

### 4.75 并行启动预热、检查点间隔与空闲合并（2026-12-15）

**设计与代码**　收集端在完成热表转换和必要的启动检查点后，按每租户内存与线程预算复用现有连接，并行预热日志事件 ID 过滤器与正文摘要。两者都成功才接收流量。内嵌完整状态增加 `writerWarmup`。压测报告增加服务就绪到计时负载前的 RSS 采样和两路最慢批次的发送、回执时间。门限覆盖启动、预热和正式负载，兼容缺少预热字段的旧报告。

**未采用的方案**　两个 152 秒同盘短测分别使用 512 KiB 首轮阈值和 768 KiB 多轮阈值。预热最长提交缩短到 1.34 和 1.56 秒，首个后台检查点却分别耗时 3.73 和 3.84 秒，两路全程写入 P99 都超过 2 秒。撤回这两个方案，启动自动阈值仍为 4 MiB。首次编译遇到 Rust 所有权错误，改为读取已初始化的会话后构建通过。

**同盘长测**　使用相同的 1000 万条应用日志、100 万条历史链路、32 个 HTTPS 搜索客户端、重复和不同 ID 交替抽查、AIOps 评估、审计和自动归档。日志、Span 各按每秒 10 批、每批 32 行的计划发送时间计算回执延迟。内嵌 DuckDB 总预算 512 MB，分给两个租户，业务负载在默认租户。4.74 中断的一轮缺少完整报告，不计入对比。两次重跑均用全新副本，命令在 `mini-apm/` 下执行，第一轮将 `v4`、`full` 换为 `v2`、`long`。

```bash
export DUCKDB_LIB_DIR="$PWD/logs/log10.Oc79sV/v5" DYLD_LIBRARY_PATH="$PWD/logs/log10.Oc79sV/v5"
bash scripts/package-rust.sh logs/p7/v4
(cd collector-rust && cargo fmt --check && cargo clippy --release --locked --offline --all-targets --no-deps -- -D warnings && cargo test --release --locked --offline)
bin=logs/p7/v4/mini-apm-collector
python3 scripts/benchmark-log-search.py --binary "$bin" --fixture logs/tier6/rich.duckdb \
  --tier-start-ms 1797109200000 --application --hours 10 --window 10 --clients 32 \
  --segmented --span-writes --large-vocabulary --hint-hours 12 --unique-misses \
  --fixed-seconds 600 --tier-interval 165 --aiops --mixed-trace-ids --trace-cache-kib 1024 \
  --duckdb-mb 512 --max-archive-write-p95-ms 100 --max-rss-mib 500 --max-write-p99-ms 100 \
  --max-archive-write-p99-ms 100 --max-minute-write-p99-ms 100 --output logs/p7/full
```

第一轮将后台触发线从 20 MiB 降到 12 MiB。第 120 秒开始的分钟内有两次检查点，日志 / Span P99 达到 118.90 / 118.75 ms。第 8 次检查点恢复行组合并，耗时 2795.62 ms，所在分钟 P99 超过 2 秒。该轮完成但逐分钟门限失败。第二轮常规检查点间隔至少 60 秒，WAL 达到 20 MiB 可提前触发，32 MiB 自动兜底保持不变。写入持续时暂缓行组合并，出现至少 5 秒写入空档且 WAL 非空时允许一次常规合并。详见设计 11.7.17。

| 日志 / Span，未标注时延迟单位为 ms | 第一轮 | 第二轮 |
| --- | ---: | ---: |
| 计时负载（秒） | 600.042 | 600.086 |
| 并行初始化 / 启动就绪 / 就绪后预热（秒） | 16.23 / 21.52 / 13.52 | 15.71 / 20.73 / 13.06 |
| 预热最长提交 | 5221.33 | 5009.61 |
| 最慢单批 | 2806.42 / 2806.73 | 558.75 / 559.12 |
| 全程写入 P95 | 25.77 / 25.85 | 26.02 / 26.36 |
| 全程写入 P99 | 90.88 / 92.28 | 60.94 / 62.62 |
| 最慢一分钟写入 P99 | 2240.62 / 2240.53 | 82.03 / 82.83 |
| 归档期间写入 P95 | 63.35 / 63.43 | 62.23 / 63.64 |
| 归档期间写入 P99 | 87.13 / 87.03 | 64.35 / 95.86 |
| 成功搜索 / 每秒 / 搜索 P95 | 458678 / 764.41 / 72.34 | 394165 / 656.85 / 121.48 |
| 链路 P95 全程 / 归档 | 3.58 / 29.29 | 5.36 / 37.81 |
| 后台检查点次数 / 最长耗时 | 9 / 2795.62 | 8 / 636.41 |
| 启动 / 预热 / 负载峰值 RSS（MiB） | 373.22 / 382.86 / 476.94 | 372.42 / 383.16 / 461.72 |

**结果与边界**　第二轮 394165 次搜索均为 HTTP 200，两路各 6000 批，写队列峰值 6，结束为 0。无写入失败、回滚、拒绝、归档或检查点失败。3 次归档各迁移 100 万行。第 8 次检查点为 413.12 ms。最慢两批均计划在第 67.300 秒发送，与第一个后台检查点重叠。最慢单批相对第一轮降低约 80%，相对 4.73 的 585 ms 仅略低。与 4.74 的 152 秒混合 ID 短测相比，就绪时间从 23.81 秒降到 20.73 秒，就绪后预热从 14.27 秒降到 13.06 秒。预热最长提交仍有 5.01 秒，未计入正式写入分位数。不同轮次文件缓存和机器负载未受控，不能单独归因于并行扫描。

第二轮写入和 RSS 门限全部通过，但搜索吞吐较第一轮降低 14.1%，第 480 秒开始的一分钟搜索 P95 达 195.57 ms。链路详情命中率 49.5%，重复 / 不同 ID 的全程 P95 为 2.76 / 6.92 ms，归档时为 5.26 / 43.20 ms。采样 RSS 无法排除短时峰值。这两轮只测同盘，没有替换 7072。下一步在稳定主机负载下交替复测搜索和链路，继续分解首个大事务和检查点耗时，并验证长期无写入空档时的文件增长和空闲合并时恢复写入的延迟。

**构建和回归**　离线 release 打包、格式、Clippy、74 项 Rust 测试全部通过。压测门限脚本回放通过，另用预热 501 MiB、其他阶段均低于 500 MiB 的合成样本验证拒绝路径。下列命令使用同一个 v4 二进制和各自独立的新目录。Java 构建及 SelfTest 通过。用 `mini.apm.collector.storage.JsonlMigrator` 对本地 `data` 连续导入两次到测试库，首次导入进程 46、链路 105、指标 18547、事件 46，第二次全部跳过。四份 JSONL 的 SHA-256 均未变化。

```bash
MAVEN_OPTS="-Dmaven.repo.local=$HOME/.m2/repository" bash scripts/build.sh
java -cp 'agent-core/target/agent-core.jar:bridge/target/bridge.jar:dist/agent/lib/asm-9.7.1.jar' mini.apm.agent.selftest.SelfTest
for script in check-checkpoint-recovery check-trace-batch check-application-logs check-log-lifecycle check-log-tiers; do
  python3 "scripts/$script.py" --binary "$bin" --output "logs/p7/$script"
done
python3 scripts/check-checkpoint-recovery.py --binary "$bin" --output logs/p7/recovery8 --cycles 8
python3 scripts/check-log-lifecycle.py --binary "$bin" --output logs/p7/split-cleanup --split-cleanup
java -Xmx128m --class-path logs/tier6/duckdb.jar scripts/fixtures/VerifyLogMix.java logs/tier6/rich.duckdb 1797109200000 logs/p7/full
```

- 关库后校验第二轮 10 个小时分区的冷热计数和哈希、192000 条新增日志唯一性、24000 条完整链路及 192000 个 Span，全部通过。本地脚本检查了 410756 行审计 JSONL 的结构和请求配对，410694 个完成请求、62 个管理开始事件，未发现未配对的开始记录。
- HTTPS 双租户测试覆盖批写回滚、去重、链路缓存失效、应用日志、冷热查询与生命周期。8 轮后台检查点在持续写入时均暂缓合并，空闲后常规检查点成功，随后强制结束测试进程。重启并行预热后恢复 75936 行，重投第一批和最后一批均不增加行数。百万行归档中途插入迟到行，2 次提交清理，暂缓 333334 行，强制重启后冷热重叠去重和重新合并通过。
- 隔离端口真实 Node / Python → demo-order → demo-stock 各 8 个 Span，父子关系、JDBC 归属和跨服务时间顺序通过。另测 OTLP HTTP JSON 迟到子 Span 后缓存刷新。首次追加验证遇到端口尚未释放，检查无监听后使用独立测试目录重试。首次只启动探针时能看到真实 500 和堆栈，没有收到文件日志。按生产接入说明开启 MDC、Tomcat 访问日志、Logstash 文件并执行 `ship-tomcat-access.py`、`ship-application-errors.py` 后，再发 `/api/orders/1?fail=true`，入口状态 500、异常堆栈、一条请求日志和一条 ERROR 的 Trace ID / Span ID 均吻合。慢请求、隔离、进程和指标也已核对。

### 4.76 大库索引预热、日志首页直接复用与磁盘空间观测（2026-12-16）

**定位**　在 `logs/p8` 中使用测试夹具的独立副本和收集端同版 DuckDB 动态库，通过本地 Python ctypes 对照写入 6000 行 traces 和 12000 行 spans。写后 ART 内存约 190 MiB，检查点 4.91 秒。将 `max_vacuum_tasks` 从 1 调到 0 后仍需 4.86 秒。单独写 traces 的检查点 1.96 秒。另一副本分段观察到索引占用随写入分批上升。昂贵的检查点与首次大量索引页写回一致，不宜仅用 WAL 大小判定冷启动成本。线上库和原夹具未改写。

**实现**　`collector-rust/src/writer.rs` 与 `log_tiering.rs` 按慢写和索引占用有界分段刷盘，启动额外检查点发生在事务提交成功之后、回执之前，单独统计。首个后台检查点提前至 WAL 达到 6 MiB，后续仍为 12 MiB，20 MiB 可跳过间隔，32 MiB 自动兜底。`log_search.rs` 在既有准入和失效机制下直接复用已脱敏首页前缀，按级别记录最近的无数据区间，在索引证明应用日志分支为空且无其他分支时跳过查询。`queries.rs` 按连接复用链路详情预编译语句。`main.rs` 增加租户内的块统计和启动诊断。压测脚本增加预置链路端到端分位数和磁盘采样，关库校验脚本增加只读行组对照。设计见 11.7.17。

**试验和失败**　首次本地探测调用了当前动态库未导出的打印函数，改用结果读取接口。135 秒试验仅按 ART 占用触发，累计执行 38 次额外检查点，且让缓存命中绕过日志队列。搜索降至 351.74 QPS，日志 / Span 写入 P99 为 509.71 / 509.19 ms。撤回该方式。第二次 142 秒试验恢复统一准入、按慢写探测并限制为最多 8 次，写入 P99 76.49 / 72.65 ms，搜索 725.18 QPS，RSS 峰值 443.58 MiB，但最慢单批仍有 636 ms。

**长测命令**　沿用 4.75 同盘独立副本、两租户预算、默认租户承载业务流量。1000 万条应用日志、100 万条既有链路、32 个 HTTPS 搜索客户端，日志和 Span 每路固定每秒 10 批、每批 32 行，归档间隔 165 秒，另有链路抽查、审计和 AIOps。三轮各使用新目录。下例为第三轮，第一轮和第二轮分别使用 `v4/full` 和 `v5/final` 两组构建名和数据目录名。

```bash
cd mini-apm
export DUCKDB_LIB_DIR="$PWD/logs/log10.Oc79sV/v5" DYLD_LIBRARY_PATH="$PWD/logs/log10.Oc79sV/v5"
bash scripts/package-rust.sh logs/p8/v6
(cd collector-rust && cargo fmt --check && cargo clippy --release --locked --offline --all-targets --no-deps -- -D warnings && cargo test --release --locked --offline)
bin=logs/p8/v6/mini-apm-collector
python3 scripts/benchmark-log-search.py --binary "$bin" --fixture logs/tier6/rich.duckdb \
  --tier-start-ms 1797109200000 --application --hours 10 --window 10 --clients 32 \
  --segmented --span-writes --large-vocabulary --hint-hours 12 --unique-misses \
  --fixed-seconds 600 --tier-interval 165 --aiops --mixed-trace-ids --trace-cache-kib 1024 \
  --sample-blocks --duckdb-mb 512 --max-archive-write-p95-ms 100 --max-rss-mib 500 \
  --max-write-p99-ms 100 --max-archive-write-p99-ms 100 --max-minute-write-p99-ms 100 \
  --output logs/p8/last
```

第一轮最慢批次与 837.12 ms 的首个后台检查点重叠，首分钟门限失败。额外检查点结束后仍有 137 和 234 ms 的慢提交。第二轮在慢写恢复到连续 4 个快批次时检查残余索引占用，持续写入期间非紧急检查点在时间预算内优先选择提交后的空档。第二、三轮额外的独立 HTTPS 客户端在主负载 30 秒后每秒顺序读取一个重复和一个不同的历史 ID，共 560 对，用于检查客户端排队影响。它的样本不计入主压测链路分位数，但会占用收集端资源并计入审计及缓存命中计数。三轮主负载保持相同。第二轮归档时 Span P99 超标，第三轮将均匀百万行清理从三笔拆为四笔，降低单笔 WAL 增量。第三轮首次启动因本地脚本和输出目录同名在创建目录时退出，改用全新目录 `last` 从头计时。

| 日志 / Span，未标注时延迟为 ms | 4.75 最终版 | 本次第一轮 | 本次第二轮 | 四笔清理 |
| --- | ---: | ---: | ---: | ---: |
| 计时负载（秒） | 600.086 | 600.073 | 600.062 | 600.09 |
| 并行初始化 / 启动就绪 / 就绪后预热（秒） | 15.71 / 20.73 / 13.06 | 15.68 / 20.80 / 15.63 | 15.77 / 20.98 / 15.00 | 15.70 / 23.56 / 15.12 |
| 预热最长提交 | 5009.61 | 513.28 | 485.71 | 485.45 |
| 预热最慢回执 | 未单列 | 1761.22 | 1638.75 | 1646.52 |
| 最慢单批 | 558.75 / 559.12 | 851.03 / 836.98 | 383.01 / 409.49 | 381.72 / 443.28 |
| 全程写入 P95 | 26.02 / 26.36 | 31.08 / 38.95 | 26.38 / 31.11 | 29.82 / 35.45 |
| 全程写入 P99 | 60.94 / 62.62 | 65.26 / 69.98 | 65.30 / 72.81 | 60.48 / 63.12 |
| 最慢一分钟写入 P99 | 82.03 / 82.83 | 254.19 / 322.33 | 101.61 / 101.52 | 86.43 / 96.26 |
| 归档期间写入 P95 | 62.23 / 63.64 | 66.55 / 82.61 | 66.57 / 93.20 | 82.19 / 77.16 |
| 归档期间写入 P99 | 64.35 / 95.86 | 69.99 / 98.71 | 75.38 / 105.20 | 99.98 / 104.33 |
| 成功搜索 / 每秒 / 搜索 P95 | 394165 / 656.85 / 121.48 | 1087289 / 1811.93 / 47.36 | 1278022 / 2129.82 / 39.67 | 1296496 / 2160.5 / 39.25 |
| 链路 P95 全程 / 归档 | 5.36 / 37.81 | 7.90 / 15.36 | 6.48 / 42.68 | 6.06 / 38.81 |
| 后台检查点次数 / 最长耗时 | 8 / 636.41 | 8 / 837.12 | 8 / 461.13 | 8 / 438.68 |
| 启动 / 预热 / 负载峰值 RSS（MiB） | 372.42 / 383.16 / 461.72 | 371.47 / 387.52 / 489.62 | 370.52 / 381.94 / 473.12 | 372.62 / 380.5 / 488.72 |

**第三轮验收**　600.09 秒内日志和 Span 各完成 6000 批，队列峰值 7，结束为 0，失败、拒绝、回滚、归档失败和后台检查点失败均为 0。空闲期 RSS 峰值 471.20 MiB，收集端四段采样最大值 488.72 MiB，低于 500 MiB，不含压测客户端。全程与最差分钟写入 P99 均通过。三段归档窗口每路合计 113 批，P95 均通过，日志 P99 99.98 ms 已极接近门限。Span P99 104.33 ms 是唯一失败项，脚本保存结果后按原门限返回 1。末次归档中四笔清理最慢提交 51.41 ms，第二轮三笔中最慢 67.57 ms。减少单笔成本后总提交时间仍约 202 ms，让行时间增加，不能据此承诺所有窗口都低于 100 ms。

**启动和尾延迟**　第三轮 110 次预置请求 P95 为 973.78 ms，包含 7 次额外检查点，检查点总计 7.17 秒，最长 1.24 秒，探测失败 0。预热单笔提交的 5 秒停顿在三轮中均未复现，但第三轮从启动到稳定负载共约 38.68 秒，4.75 为 33.79 秒。计时负载最慢日志和 Span 分别始于第 404.0、482.2 秒，都在归档窗口之间，分别与 412.59、427.06 ms 的检查点重叠。最慢单批较 4.75 缩短，但仍有明显阻塞。

**搜索和链路**　第三轮搜索吞吐为 4.75 的 3.29 倍，首页复用率 83.76%。主压测混合链路查询共 9921 次，P95 比 4.75 高 0.70 ms，归档期 176 次，高 1.00 ms。重复 / 不同 ID 的全程 P95 为 5.29 / 6.69 ms，归档期 6.84 / 38.81 ms。独立低速 HTTPS 抽查 1120 次，合并 P95 1.41 ms，负载与客户端调度不同，不替代主结果。链路 P95 相比第二轮下降，但相对 4.75 未达优化目标。

**磁盘**　第三轮 256 KiB 块从就绪时 4240 个升至预置后 4400 个，计时第 30 秒至关库为 4398 个，文件 1099.51 MiB，较就绪增加 39.5 MiB。归档 300 万行后有 774 个空闲块，停止负载约 8.57 秒后观测到 1.80 秒的空闲合并完成，推迟合并计数和 WAL 归零，782 个空闲块可复用，约 195.5 MiB，占 17.78%。第三轮同时在 APFS 对同一测试主库用只读 `F_LOG2PHYS_EXT` 每 30 秒统计连续设备区段，首次约在计时第 18 秒，761 段，末次负载内采样 815 段，关库后 820 段，较首次增长 7.75%，采样时文件大小相同。辅助脚本也检查了空文件、普通文件和稀疏文件。此指标不覆盖 WAL、审计和冷文件。三轮使用独立副本，无法合并成同一库的半小时趋势，也不能外推多日物理碎片和 SSD 写放大。

**校验命令**　路径均从 `mini-apm/` 开始。下列压测、回归和迁移输出目录都必须使用新路径。临时脚本与原始数据只保存在本地 `logs/p8/`。

```bash
for suite in check-checkpoint-recovery check-trace-batch check-application-logs check-log-lifecycle check-log-tiers; do
  python3 "scripts/$suite.py" --binary "$bin" --output "logs/p8/$suite-6"
done
python3 scripts/check-log-lifecycle.py --binary "$bin" --output logs/p8/split6 --split-cleanup
python3 scripts/check-checkpoint-recovery.py --binary logs/p8/v5/mini-apm-collector --cycles 8 --output logs/p8/recovery8
java -Xmx128m --class-path logs/tier6/duckdb.jar scripts/fixtures/VerifyLogMix.java \
  logs/tier6/rich.duckdb 1797109200000 logs/p8/last
python3 scripts/sample-file-runs-macos.py logs/p8/last/mini-apm.duckdb
MAVEN_OPTS="-Dmaven.repo.local=$HOME/.m2/repository" bash scripts/build.sh
java -cp 'agent-core/target/agent-core.jar:bridge/target/bridge.jar:dist/agent/lib/asm-9.7.1.jar' mini.apm.agent.selftest.SelfTest
shasum -a256 data/*.jsonl > logs/p8/before
for i in 1 2; do
  java -cp 'collector/target/classes:collector/target/lib/*' mini.apm.collector.storage.JsonlMigrator data logs/p8/migration.duckdb
done
shasum -a256 -c logs/p8/before
```

**构建和自测**　Rust 离线 release 打包、fmt、Clippy 和 77 项测试通过。Java 离线构建、SelfTest 通过。只读迁移到独立库，进程、链路、指标、事件首次分别导入 46、105、18547、46 条，第二次全部跳过，失败 0，四份原文件 SHA-256 不变。第二轮版另做 8 次推迟合并、强停、WAL 恢复和重复提交，核对 73056 行通过。

**端到端**　第三轮版五项回归与分段清理专项均通过，覆盖 TLS、跨租户隔离、块统计权限、重复写入、回滚、强停恢复、迟到数据和冷热重合重建。专项中三笔清理已提交，另 25 万行延后。对三轮结果库分别执行关库校验，每轮十小时冷热日志计数和哈希一致，新增 192000 条应用日志、24000 条完整链路及 192000 个 Span。第三轮热日志 67 个行组，7192000 个持久化槽位，等于可见行数，链路和 Span 差额也均为 0。独立解析第三轮 1313325 条审计事件，1313263 个唯一完成请求，62 对管理操作开始和结束，未发现残缺行或缺失配对。

在独立端口用本地脚本 `python3 logs/p8/new-real-6.py real6`、`python3 logs/p8/new-otlp-fragments-6.py`、`python3 logs/p8/check-demo-6.py shipped6` 发真实请求。Node 和 Python 分别经过两级 Java 各 8 个 Span，服务分布 2 / 3 / 3，检查 HTTP EXIT 与下游 ENTRY 父子关系、JDBC 和时间顺序。OTLP JSON 迟到子 Span 能刷新缓存。真实 500 经请求日志和 ERROR 采集脚本回查到同一 Trace 和 Span，堆栈 4096 字符，M1 隔离、指标、进程与慢请求通过。未替换日常运行服务。

**下一步**　分别记录归档导出、同步与清理时的单批排队和链路读耗时，重点复测不同 ID 的冷查和检查点重叠时的最慢写入。在同一数据库上按固定保留周期多轮回补和归档，继续观察区段数及空闲块复用。

### 4.77 归档刷盘让行、日志首页失效范围和链路冷查（2026-12-19）

**实现**　Rust 收集端的 `log_tiering.rs` 让受管理的多分片归档在持续写入时先等一个有上限的写入空档，再同步 Parquet。分片、清单和目录的同步顺序不变，热表清理仍在发布后提交。新增 `syncYieldUs`、`publishStartMs` 和 `publishEndMs`。`log_search.rs` 在本地发布及分段删除时保留确定不涉及旧分区的首页，仍撤销空区间和在途填充。外部导入继续清空。`queries.rs` 的内嵌链路查询改为直接读列，只反序列化标签，在 Rust 中按与摘要查询一致的顺序排列 Span。设计及运行参数见 11.7.17 和生产上报文档。

**压测方法**　复用 4.76 的原始夹具，分别复制到新的同盘目录。1000 万条应用日志、100 万条历史链路，32 个 HTTPS 搜索客户端，混合重复和不同的链路 ID，开启审计和 AIOps。两租户共享 512 MB DuckDB 配额，业务流量使用默认租户，日志和 Span 每路固定 10 批/秒、32 行/批。每 30 秒采样块和主库文件区段。正式长测沿用上一轮独立进程每秒顺序发出一次重复和一次不同 ID 的请求，合计 560 对，不混入主链路 P95。短测和长测使用不同的归档频率。执行命令如下，短测使用第一版构建和 `--fixed-seconds 143 --tier-interval 42`，输出目录为 `logs/p9/pilot`。

```bash
cd mini-apm
export DUCKDB_LIB_DIR="$PWD/logs/log10.Oc79sV/v5" DYLD_LIBRARY_PATH="$PWD/logs/log10.Oc79sV/v5"
bash scripts/package-rust.sh logs/p9/v2
(cd collector-rust && cargo fmt --check && cargo clippy --release --locked --offline --all-targets --no-deps -- -D warnings && cargo test --release --locked --offline)
bin=logs/p9/v2/mini-apm-collector
python3 scripts/benchmark-log-search.py --binary "$bin" --fixture logs/tier6/rich.duckdb \
  --tier-start-ms 1797109200000 --application --hours 10 --window 10 --clients 32 \
  --segmented --span-writes --large-vocabulary --hint-hours 12 --unique-misses \
  --fixed-seconds 600 --tier-interval 165 --aiops --mixed-trace-ids --trace-cache-kib 1024 \
  --sample-blocks --duckdb-mb 512 --max-archive-write-p95-ms 100 --max-rss-mib 500 \
  --max-write-p99-ms 100 --max-archive-write-p99-ms 100 --max-minute-write-p99-ms 100 \
  --output logs/p9/full
```

**短测及自测**　第一版只改动归档和首页复用。143 秒短测完成三次百万行归档，搜索 1445.43 QPS，归档写入 P99 为 83.39 / 92.82 ms，最慢 Span 批次 509.01 ms，与 485.62 ms 检查点重叠。新增分段统计显示发布前存在 120.90 ms 的单批，三次归档的发布后阶段各只有 4 批。第二版加入链路查询变更。首次 Rust 测试 76 通过、1 失败，测试误从已脱敏的旧 JDBC Span 读取自定义标签。修正测试，显式检查 JDBC 标签清理、HTTP 嵌套标签、相同时间戳排序、新旧查询结果相同及页面缓存失效边界。release 构建、fmt、Clippy 和 77 项测试通过。

| 指标（除标注外为毫秒，写入为日志 / Span） | 4.76 最终版 | 4.77 本轮 |
| --- | ---: | ---: |
| 计时负载（秒） | 600.09 | 600.051 |
| 并行初始化 / 启动就绪 / 就绪后预热（秒） | 15.70 / 23.56 / 15.12 | 16.70 / 21.61 / 19.54 |
| 预热最长提交 | 485.45 | 611.65 |
| 预热最慢回执 | 1646.52 | 2787.34 |
| 最慢单批 | 381.72 / 443.28 | 715.59 / 804.15 |
| 全程写入 P95 | 29.82 / 35.45 | 36.25 / 45.32 |
| 全程写入 P99 | 60.48 / 63.12 | 76.22 / 98.60 |
| 最慢一分钟写入 P99 | 86.43 / 96.26 | 216.48 / 316.65 |
| 归档期间写入 P95 | 82.19 / 77.16 | 67.73 / 74.71 |
| 归档期间写入 P99 | 99.98 / 104.33 | 69.90 / 103.35 |
| 成功搜索 / 每秒 / 搜索 P95 | 1296496 / 2160.5 / 39.25 | 962475 / 1603.99 / 55.36 |
| 链路 P95 全程 / 归档 | 6.06 / 38.81 | 9.13 / 29.99 |
| 后台检查点次数 / 最长耗时 | 8 / 438.68 | 8 / 756.51 |
| 启动 / 预热 / 负载峰值 RSS（MiB） | 372.62 / 380.5 / 488.72 | 381.61 / 386.42 / 457.23 |

**600 秒验收**　32 并发完成 962475 次日志检索，链路详情 10433 次，日志与 Span 各 6000 批。采样中收集端 RSS 最大 457.23 MiB，空闲期 442.08 MiB，不包括压测进程。队列峰值 7，最后为 0，未发生拒绝、回滚、写入失败或归档失败。首页复用 83.00%。独立低速客户端校验 1120 条响应，P95 为 2.91 ms，不替换同进程主压测的 9.13 ms。相对 4.76，归档窗口内的链路 P95、日志 P99 和 Span P99 均下降，全程链路 P95、全程写入 P99 和搜索吞吐回退。两轮跨日，当前主机另有存储管理等活动，不能只凭这两轮确定代码对吞吐的影响。

**失败窗口**　保留原有门槛。完整负载 P99、归档 P95 及内存通过，脚本在保存结果后因 0、60、300、360、480 秒开始的分钟窗口里至少一路 P99 超标，以及归档 Span P99 103.35 ms 返回 1。首次检查点 756.51 ms 与两路最慢单批重叠，发生在计时第 29 秒附近。归档期间两路各 106 批，Span 最慢两批为 103.35 和 104.38 ms，均计划从清单发布前开始。三次清单发布各约 29–34 ms，期间无计划发送的写入，发布后阶段每轮仅 4 批。分片刷盘合计分别为 331、345、438 ms，刷盘前额外等待约 586、553、471 ms，最慢删除提交分别为 51、52、53 ms。仅凭分组无法把最慢请求归因给某一次同步。

**磁盘观测**　主库在就绪与预置后分别为 4240 和 4392 个块，增加 38 MiB。计时阶段到关库均为 1098.01 MiB。停止压力约 8 秒后推迟合并和 WAL 均归零，空闲检查点耗时 2.06 秒。关库后可用块 778 个，合计 194.5 MiB，占 17.71%。同一主库用 `python3 scripts/sample-file-runs-macos.py logs/p9/full/mini-apm.duckdb` 抽样。预置后同文件大小的首次采样为 1037 段，关库后为 1257 段，增加 21.22%。区段变化包含 APFS 写时复制影响，不能据此推断长期碎片率。

**同机复测**　长测结束和所有回归退出后，分别使用 4.76 末轮保留的 `logs/p8/v6` 和本轮 `logs/p9/v2`，DuckDB 动态库 SHA-256 相同。按上面的短测命令依次运行，分别输出到 `logs/p9/old` 和 `logs/p9/new`，每次新复制一份夹具，均无额外低速客户端。短测使用较密的归档计划，不能对等代替长测。

| 指标（除标注外为毫秒，写入为日志 / Span） | 4.76 同机 | 4.77 同机 |
| --- | ---: | ---: |
| 计时负载（秒） | 143.017 | 143.044 |
| 并行初始化 / 启动就绪 / 就绪后预热（秒） | 16.17 / 18.43 / 17.95 | 18.98 / 21.43 / 17.09 |
| 预热最长提交 | 589.01 | 673.77 |
| 预热最慢回执 | 2229.17 | 2023.04 |
| 最慢单批 | 329.27 / 329.47 | 328.94 / 333.86 |
| 全程写入 P95 | 37.78 / 43.63 | 35.13 / 39.73 |
| 全程写入 P99 | 64.31 / 79.96 | 68.41 / 81.87 |
| 最慢一分钟写入 P99 | 67.65 / 99.15 | 89.84 / 97.62 |
| 归档期间写入 P95 | 64.51 / 93.36 | 68.41 / 81.22 |
| 归档期间写入 P99 | 71.55 / 105.01 | 81.80 / 95.79 |
| 成功搜索 / 每秒 / 搜索 P95 | 247720 / 1732.1 / 50.06 | 279314 / 1952.65 / 43.78 |
| 链路 P95 全程 / 归档 | 11.38 / 23.47 | 7.41 / 31.76 |
| 后台检查点次数 / 最长耗时 | 2 / 403.59 | 2 / 384.75 |
| 启动 / 预热 / 负载峰值 RSS（MiB） | 376.41 / 388.31 / 449.58 | 373.66 / 393.98 / 472.28 |

同机短测中，上版归档 Span P99 为 105.01 ms，超过 100 ms。新版为 95.79 ms，所有短测门槛通过。新版的搜索吞吐提升 12.7%，全程链路 P95 下降 34.9%，但归档链路 P95 增至 31.76 ms，写入 P99 与内存也有上升。A、B 顺序执行且各一次，主机负载波动，不能认定有稳定同幅收益。归档 Span P99 在长测中仍未通过。

**回归验证**　以下命令均在主工程内执行，使用独立目录，未切换日常 7072 服务。

```bash
for suite in check-log-lifecycle check-checkpoint-recovery check-trace-batch check-application-logs check-log-tiers; do
  python3 "scripts/$suite.py" --binary "$bin" --output "logs/p9/full-$suite"
done
python3 scripts/check-log-lifecycle.py --binary "$bin" --output logs/p9/full-split --split-cleanup
java -Xmx128m --class-path logs/tier6/duckdb.jar scripts/fixtures/VerifyLogMix.java \
  logs/tier6/rich.duckdb 1797109200000 logs/p9/full
MAVEN_OPTS="-Dmaven.repo.local=$HOME/.m2/repository" bash scripts/build.sh
java -cp 'agent-core/target/agent-core.jar:bridge/target/bridge.jar:dist/agent/lib/asm-9.7.1.jar' mini.apm.agent.selftest.SelfTest
shasum -a256 data/*.jsonl > logs/p9/before
for i in 1 2; do
  java -cp 'collector/target/classes:collector/target/lib/*' mini.apm.collector.storage.JsonlMigrator data logs/p9/migration.duckdb
done
shasum -a256 -c logs/p9/before
```

- 五项回归和分段清理专项通过，覆盖 TLS、隔离、重复写入、回滚、强停重启、迟到日志、清理时冷热重合及重新合并。十小时冷热日志按小时计数和哈希相同，新增 192000 条日志、24000 条完整链路和 192000 个 Span。热日志 67 个行组，持久化槽位等于可见行数 7192000，链路和 Span 差额也均为零。用本地脚本 `python3 logs/p9/validate-audit.py full` 逐行检查 979874 条审计记录，完成请求 979812 个，管理操作 62 对。
- Java 构建和 SelfTest 通过。JSONL 迁移按进程、链路、指标、事件依次导入 46、105、18547、46 条，第二次全部跳过，失败 0，四份原文件 SHA-256 不变。
- 本地临时脚本 `python3 logs/p9/new-real.py real`、`python3 logs/p9/new-otlp-fragments.py`、`python3 logs/p9/check-demo.py shipped` 验证真实 HTTP、OTLP 迟到子 Span 刷新和应用日志关联。Node、Python 两条跨服务链各 8 个 Span，服务分布均为 2 / 3 / 3，HTTP 出口与下游入口父子关系、JDBC、时间顺序均通过。真实 500 的请求日志、应用 ERROR、4096 字符异常堆栈定位到同一链路和 Span，类加载隔离、慢请求、指标和进程检查通过。临时脚本和压测原始数据未纳入源码。

**下一步**　保留 100 ms 和 500 MiB 的门槛。优先定位首次检查点内索引与数据写回用时，并在写入和独立链路读客户端记录排队、执行及回执时间，重复交替运行同盘长测，判断尾部停顿与主机负载的关系。

### 4.78 检查点触发量、归档写入让行与日志空结果查询（2026-12-20）

**基线与设计**　基于 4.77 本地版继续，保留此前的索引预热、后台检查点最小间隔、分片及目录同步、审计、提交后回执与租户隔离。上轮两路最慢批次与首次 756.51 ms 检查点重叠，归档 Span P99 为 103.35 ms。对小预算自动分层租户，预热后持续写入时首次 WAL 触发量降至 3 MiB，上次成功检查点较慢时常规触发量降至 9 MiB。记录检查点前的 WAL 文件大小，便于区分工作量和时延。详细条件见 11.7.17。多分片归档期间，在复制和刷盘前各自给在线写入让行。批量上报等待第一个相邻请求合并的时间最多 10 ms，仍取显式配置与该上限的较小值。内嵌应用日志查询在取得原有准入许可之后，复用同一快照内的最大提交时间及小时摘要，精确子串条件能证明没有匹配时省去读取连接。未放宽缓存有效期和可见性规则。

**试验与修正**　第一版使用相同夹具、143 秒、42 秒归档间隔、无独立低速探测。短测把最近一秒有慢写时的批量等待上限从 5 ms 改为 8 ms，仅在刷盘前等待。三个后台检查点耗时为 356、391、397 ms。搜索 1969.99 QPS，RSS 峰值 437.84 MiB。完整的前两分钟写入 P99 均通过，最后不足一分钟只有每路 230 批，日志 / Span P99 达 124.38 / 124.32 ms，归档 Span P99 为 107.94 ms，门槛失败。查看提交记录发现相邻的 46 和 41 ms 提交，因此第二版撤回按最近慢写延长等待的策略，改为只在多分片归档中等待首个相邻请求，并在复制前额外让行。

**命令和负载**　使用同盘独立副本、1000 万条应用日志和 100 万条历史链路。32 个 HTTPS 搜索客户端，另有混合 ID 链路读、AIOps、日志和 Span 两条固定速率写入流，各 10 批/秒，每批 32 行。两租户共享 512 MB DuckDB 配置，业务流量由默认租户承载。RSS 门槛针对收集端进程的启动、预热、计时负载和空闲阶段采样峰值。沿用 4.77 的独立低速链路探测和文件区段抽样。未切换日常 7072 服务。下列命令在新输出目录中执行。

```bash
cd mini-apm
export DUCKDB_LIB_DIR="$PWD/logs/log10.Oc79sV/v5" DYLD_LIBRARY_PATH="$PWD/logs/log10.Oc79sV/v5"
bash scripts/package-rust.sh logs/p10/v4
(cd collector-rust && cargo fmt --check && cargo clippy --release --locked --offline --all-targets --no-deps -- -D warnings && cargo test --release --locked --offline)
bin=logs/p10/v4/mini-apm-collector
python3 scripts/benchmark-log-search.py --binary "$bin" --fixture logs/tier6/rich.duckdb \
  --tier-start-ms 1797109200000 --application --hours 10 --window 10 --clients 32 \
  --segmented --span-writes --large-vocabulary --hint-hours 12 --unique-misses \
  --fixed-seconds 600 --tier-interval 165 --aiops --mixed-trace-ids --trace-cache-kib 1024 \
  --sample-blocks --duckdb-mb 512 --max-archive-write-p95-ms 100 --max-rss-mib 500 \
  --max-write-p99-ms 100 --max-archive-write-p99-ms 100 --max-minute-write-p99-ms 100 \
  --output logs/p10/steady
```

**首轮长测与修正**　第二版（`logs/p10/v2`、`logs/p10/full`）完成全部 600 秒。归档两路各 121 批，P99 为 66.92 / 67.01 ms，后九分钟每路每分钟 600 批的 P99 均通过。首分钟失败，日志和 Span P99 分别为 273.72 和 273.84 ms。两路的最慢请求都计划在第 400 ms 发送，最晚约 1148 ms 收到响应。此时后台检查点还未开始，首次索引预热仍在运行。最后一次额外索引检查点耗时 730.18 ms，启动后共触发 8 次。原判断将追加行和失效处理也计入慢提交，经检查窗口内有 144.55 ms 的追加行且没有超过 20 ms 的提交。第三版改为仅使用单写线程刚完成的成功事务的 COMMIT 计时，已触发探测且连续 16 个链路事务提交低于 50 ms 时退出预热，在轻量状态和压测结果中区分启动与计时阶段的索引检查点。保留第一分钟全部请求。


**中止试验**　第三版在两段冷索引加载之间提前退出预热，只有 4 次索引检查点。最后一次之后仍有多笔 100–224 ms 的提交。第一个后台检查点在 WAL 仅 3.77 MiB 时便耗时 2810 ms，期间一次追加行耗时 2723 ms。确认首分钟必然超标后，停止该隔离测试进程，客户端收到连接拒绝。该次没有完整的 `result.json`，不纳入长测对比。第四版撤销连续 16 次快速提交即提前退出的条件，增加跨越快速提交间隔仍能识别后续冷加载的测试，保留 45 秒、128 次成功事务及最多 8 次探测的上限。最终命令见上方。

| 指标（除标注外为毫秒，写入为日志 / Span） | 4.77 同盘基线 | 4.78 第二版 | 4.78 第四版 |
| --- | ---: | ---: | ---: |
| 计时负载（秒） | 600.051 | 600.091 | 600.067 |
| 并行初始化 / 启动就绪 / 就绪后预热（秒） | 16.70 / 21.61 / 19.54 | 16.35 / 21.61 / 17.52 | 17.62 / 23.97 / 15.15 |
| 预热最长提交 | 611.65 | 505.34 | 474.97 |
| 预热最慢回执 | 2787.34 | 1923.16 | 1863.31 |
| 最慢单批 | 715.59 / 804.15 | 743.27 / 747.80 | 393.73 / 487.94 |
| 全程写入 P95 | 36.25 / 45.32 | 29.64 / 34.99 | 30.56 / 36.00 |
| 全程写入 P99 | 76.22 / 98.60 | 57.53 / 67.01 | 62.50 / 70.31 |
| 最慢一分钟写入 P99 | 216.48 / 316.65 | 273.72 / 273.84 | 74.95 / 93.89 |
| 归档期间写入 P95 | 67.73 / 74.71 | 49.44 / 50.02 | 49.05 / 48.97 |
| 归档期间写入 P99 | 69.90 / 103.35 | 66.92 / 67.01 | 84.55 / 87.15 |
| 成功搜索 / 每秒 / 搜索 P95 | 962475 / 1603.99 / 55.36 | 1213980 / 2022.99 / 42.42 | 1221542 / 2035.68 / 41.96 |
| 链路 P95 全程 / 归档 | 9.13 / 29.99 | 6.58 / 8.00 | 6.42 / 11.27 |
| 后台检查点次数 / 最长耗时 | 8 / 756.51 | 10 / 424.24 | 10 / 460.58 |
| 启动 / 预热 / 负载峰值 RSS（MiB） | 381.61 / 386.42 / 457.23 | 371.05 / 376.59 / 451.52 | 370.03 / 375.86 / 455.91 |

**最终长测通过**　`logs/p10/steady/result.json` 记录 600.067 秒，脚本按原有门槛退出 0。独立复核 10 个非重叠的一分钟窗口共 20 组，每组 600 批，均包含开始阶段和检查点重叠的请求。归档期间每路合计 125 批，分成三次分别有 41、42、42 批。按计划发送时刻划分，日志 / Span P99 单位为 ms。

| 分钟 | 日志 P99 | Span P99 |
| ---: | ---: | ---: |
| 1 | 41.44 | 47.96 |
| 2 | 71.17 | 93.83 |
| 3 | 63.35 | 66.41 |
| 4 | 44.58 | 54.83 |
| 5 | 55.65 | 63.13 |
| 6 | 57.33 | 68.24 |
| 7 | 38.70 | 46.92 |
| 8 | 66.67 | 81.15 |
| 9 | 74.95 | 93.89 |
| 10 | 55.26 | 52.67 |

| 归档窗口 | 日志 P99 | Span P99 |
| ---: | ---: | ---: |
| 1 | 64.97 | 78.74 |
| 2 | 72.82 | 72.76 |
| 3 | 96.01 | 96.10 |

**停顿和吞吐**　初始索引检查点 6 次，共 7.28 秒，探测失败 0。正式负载 `fixed.loadIndexCheckpoints` 为 0。10 次后台检查点总计 3.95 秒，首次 390.59 ms，最长 460.575 ms，比 4.77 最长缩短约 39%。仍有个别写入等待，最慢两批都与第 438 秒的检查点重叠。三轮归档各约 4.1、4.2、4.2 秒，较基线 3.4–3.7 秒更长。第三轮最大分片同步 106.17 ms，该窗口中两路的最慢回执都在 97 ms 以内。脚本采样到队列峰值 7，结束为 0，写入失败、拒绝、回滚、归档失败、检查点失败均为 0。收集端空闲期峰值 435.94 MiB，四段峰值 455.91 MiB。

本轮日志检索 1221542 次均成功，首页命中率 83.62%，另有 152661 次由摘要直接排除。相对 4.77 的 600 秒基线，搜索吞吐增加 26.9%，链路 P95 降低 29.7%，归档链路 P95 降低 62.4%。归档日志 P99 比 4.77 高 14.65 ms，仍低于 100 ms。全程链路 10180 次，归档 210 次。独立低速客户端 1120 次请求的 P95 为 1.73 ms，未混入主结果。主机负载存在波动，不能将两轮差值全部归因于代码，也不能用一次长测推断所有机器的最差延迟。

**磁盘**　计时期间数据库维持 4412 个 256 KiB 块，空闲合并后 WAL 归零，793 块可复用（198.25 MiB，17.97%）。`python3 scripts/sample-file-runs-macos.py logs/p10/steady/mini-apm.duckdb` 每约 30 秒抽样。从预置后首次相同文件大小的采样到关库，APFS 连续区段 803 → 856，增长 6.60%。仅覆盖主库，本次不推算多天趋势。

**回归命令**　Rust 离线 release 打包、fmt、Clippy、80 项测试通过。Java 和迁移检查在第二版后执行，第三、四版仅改变 Rust 和压测诊断。两轮完整长测均在各自服务关闭后执行独立验证，以下为最终版命令和本轮 Java 命令。

```bash
for suite in check-log-lifecycle check-checkpoint-recovery check-trace-batch check-application-logs check-log-tiers; do
  python3 "scripts/$suite.py" --binary "$bin" --output "logs/p10/steady-$suite"
done
python3 scripts/check-log-lifecycle.py --binary "$bin" --output logs/p10/steady-split --split-cleanup
java -Xmx128m --class-path logs/tier6/duckdb.jar scripts/fixtures/VerifyLogMix.java \
  logs/tier6/rich.duckdb 1797109200000 logs/p10/steady
MAVEN_OPTS="-Dmaven.repo.local=$HOME/.m2/repository" bash scripts/build.sh
java -cp 'agent-core/target/agent-core.jar:bridge/target/bridge.jar:dist/agent/lib/asm-9.7.1.jar' mini.apm.agent.selftest.SelfTest
shasum -a256 data/*.jsonl > logs/p10/before
for i in 1 2; do
  java -cp 'collector/target/classes:collector/target/lib/*' mini.apm.collector.storage.JsonlMigrator data logs/p10/migration.duckdb
done
shasum -a256 -c logs/p10/before
```

**验证结果**　五项回归及分段清理专项均通过。包括 TLS 鉴权、租户隔离、去重、回滚、强停后 WAL 重放、日志上下文、冷热联合查询、发布和迟到数据重合。分段清理专项中先提交三笔，延后 25 万行，重启后合并通过。最终版关库校验通过，十个小时分区的冷热行数与哈希均一致，新增 192000 条应用日志、24000 条完整链路、192000 个 Span。热日志 68 个行组，7192000 个持久化槽位等于可见行数，链路与 Span 的差额也为 0。用临时脚本 `python3 logs/p10/validate-audit.py steady` 验证 1238670 条可解析审计事件，1238608 个唯一完成请求，62 对管理操作。Java 构建和 SelfTest 通过。进程、链路、指标、事件四个 JSONL 文件首次分别导入 46、105、18547、46 条，重复导入全部跳过，无失败，原文件 SHA-256 未变。

在独立端口运行本地脚本 `python3 logs/p10/new-real-steady.py real-steady`、`python3 logs/p10/new-otlp-fragments-steady.py`、`python3 logs/p10/check-demo-steady.py shipped-steady`。Node 和 Python 到两级 Java 均为 8 个 Span，分布 2 / 3 / 3，HTTP 出口父子关系、时间顺序与 JDBC 归属通过。OTLP 迟到子 Span 刷新、真实 500 堆栈与请求日志和应用 ERROR 关联、类隔离、指标、进程和慢请求均通过。临时脚本和原始结果留在本地。下一步重点观察连续多周期的最慢单批、归档让行对积压的影响和多租户同时施压时的尾延迟。

### 4.79 容量保护、离线恢复与逐次归档验收（2026-12-20）

**设计和实现**　Rust 内嵌库为数据盘和托管冷盘各加独立采样。低空间时数据盘暂停新上报，冷盘暂停新归档。原生和 OTLP 路径共用准入检查。查询角色可查看 `/api/system/ready` 和轻量状态中的 `diskGuard`。复用离线缓存和锁文件中已有的 libc 0.2.191 调用 statvfs，无新增运行服务。恢复工具使用 Python 标准库，随离线包交付。约束和边界见设计 11.7.18。日常 7072 服务未切换。

**构建及故障演练**　在项目目录使用已有 DuckDB 库，输出均为独立目录。压测时使用 v1，随后增加备份工具和文件校验清单的打包步骤，release 中可执行文件与动态库和 v1 逐字节一致。

```bash
cd mini-apm
d=logs/p11
export DUCKDB_LIB_DIR="$PWD/logs/log10.Oc79sV/v5" DYLD_LIBRARY_PATH="$PWD/logs/log10.Oc79sV/v5"
bash scripts/package-rust.sh "$d/v1"
bin="$d/v1/mini-apm-collector"
python3 scripts/check-disk-guard.py --binary "$bin" --output "$d/guard"
python3 scripts/check-collector-snapshot.py --binary "$bin" --output "$d/snapcheck"
bash scripts/package-rust.sh "$d/release"
(cd "$d/release" && shasum -a 256 -c SHA256SUMS && cmp ../v1/mini-apm-collector mini-apm-collector && cmp ../v1/libduckdb.dylib libduckdb.dylib)
```

- 就绪无凭据 401、上报身份 403，查询身份按状态返回 200 或 503，均核对审计。提高门槛模拟数据盘空间不足，原生应用日志和 OTLP 三信号两种编码共 7 次均收到 503 和重试提示。未进入队列，没有失败事务。冷盘受限时重发相同日志仍只有一行。替换默认租户冷目录，跳过归档，同一进程另一租户仍正常。恢复原目录后自动发布，正文检索只返回一条冷数据。未实际填满磁盘。
- 在两个租户写入同 ID 不同内容的冷热日志，停机备份，恢复到新目录后以独立 HTTPS 服务查询，每租户仅命中自己的两条记录。运行中复制、遗留 WAL、覆盖已有目录、错误摘要、同长度分片损坏、缺片和符号链接均被拒绝。另用打包脚本验证双库热数据模式。未做 Linux 目标机、跨主机自动切换或在线快照。
- 固定负载脚本补齐逐分钟应有样本量、窗口顺序及每次归档独立 P99。离线脚本回放 4.78 的 steady 通过，full 如实报出首分钟双路超标。对内存副本分别注入单次归档达到 100 ms、缺分钟、缺一批、检查点失败、空闲 RSS 达到 500 MiB、缺归档和查询拒绝，均判定失败。

**长测命令**　沿用 4.78 的同盘负载与独立低速链路探测。隔离实例上的磁盘保护和小快照演练与本轮长测有时间重叠。启动、预热和并发阶段均计入内存检查。

```bash
python3 scripts/benchmark-log-search.py --binary "$bin" --fixture logs/tier6/rich.duckdb \
  --tier-start-ms "$(cat logs/tier6/start)" --application --hours 10 --window 10 --clients 32 \
  --segmented --span-writes --large-vocabulary --hint-hours 12 --unique-misses \
  --fixed-seconds 600 --tier-interval 165 --aiops --mixed-trace-ids --trace-cache-kib 1024 \
  --sample-blocks --duckdb-mb 512 --max-archive-write-p95-ms 100 --max-rss-mib 500 \
  --max-write-p99-ms 100 --max-archive-write-p99-ms 100 --max-minute-write-p99-ms 100 \
  --output "$d/full"
```

**外接盘验收失败**　`logs/p11/full/result.json`，同盘 600.204 秒。1088925 次检索全部成功，1814.26 次/秒，日志 P95 全程 / 归档 47.84 / 68.52 ms，链路 8.08 / 10.74 ms。启动、预热、负载、空闲 RSS 采样峰值依次为 370.98、383.45、466.83、351.70 MiB。队列峰值 8，末值 0，写入失败、拒绝、回滚、容量保护拒收和延期均为 0。审计 1106217 行可解析，1106155 个唯一完成事件，62 个管理请求的前后记录配对。

| 写入口径 | 日志 P99（ms） | Span P99（ms） |
| --- | ---: | ---: |
| 全程每路 6000 批 | 125.06 | 134.99 |
| 按分钟，每路每分钟 600 批 | 104.30 / 53.34 / 62.40 / 50.13 / 719.72 / 65.34 / 61.70 / 124.32 / 159.07 / 60.08 | 102.03 / 58.63 / 68.97 / 62.30 / 720.08 / 87.72 / 76.55 / 124.37 / 161.62 / 70.36 |
| 三次归档，分别 42 / 41 / 42 批 | 68.19 / 109.10 / 74.21 | 71.33 / 139.81 / 74.11 |
| 归档合并，每路 125 批 | 74.21 | 109.03 |

第 1、5、8、9 分钟和第二次归档未通过。慢批次集中在第二次归档清单发布前，该次最慢分片同步 97.07 ms，清理单次提交最多 50.75 ms。共 10 次后台检查点，无失败，计时阶段额外索引检查点为 0。两路最慢单批分别为 1299.04 / 1298.66 ms，均计划于 254900 ms 发出，和第 5 次检查点重叠 1290.732 ms。对应追加行 1283.434 ms。单个检查点持续时间对磁盘延迟敏感，仅凭窗口重叠不能断定全部原因。

**构建、关库校验和回归**　以下在项目目录执行，`d`、`bin` 沿用上方。临时驱动脚本和原始报告位于本地忽略目录。

```bash
(cd collector-rust && cargo fmt --check && cargo clippy --release --locked --offline --all-targets --no-deps -- -D warnings && cargo test --release --locked --offline)
bash "$d/java"
python3 scripts/check-mixed-result.py "$d/full/result.json"
python3 "$d/validate-audit.py" full
for suite in check-log-lifecycle check-checkpoint-recovery check-trace-batch check-application-logs check-log-tiers; do
  python3 scripts/$suite.py --binary "$bin" --output "$d/full-$suite"
done
python3 "$d/new-real.py" real-retry
python3 scripts/check-log-lifecycle.py --binary "$bin" --output "$d/split-retry" --split-cleanup
python3 "$d/new-otlp-fragments.py"
python3 "$d/check-demo.py" shipped
python3 scripts/collector-snapshot.py backup --data "$d/full" --archive-root "$d/full/auto" --output "$d/backup"
python3 scripts/collector-snapshot.py verify --snapshot "$d/backup/snapshot" --digest "$DIGEST"
python3 scripts/collector-snapshot.py restore --snapshot "$d/backup/snapshot" --digest "$DIGEST" --output "$d/restore"
java -Xmx128m --class-path logs/tier6/duckdb.jar scripts/fixtures/VerifyLogMix.java \
  logs/tier6/rich.duckdb "$(cat logs/tier6/start)" "$d/full" "$d/verification"
```

- Rust 格式、Clippy 和 81 项单测通过。Java 离线构建及 SelfTest 通过。原始 JSONL 只读迁移到新库，进程 / 链路 / 指标 / 事件首次导入 46 / 105 / 18547 / 46 条，第二次全部跳过，四份原件 SHA-256 不变。
- 本机两租户原库和恢复副本分别执行关库核验。40 个文件，备份及回读 138.42 秒，独立校验 0.69 秒，恢复及回读 107.56 秒。仅为本次同盘操作耗时，不含重启。用单独的 verification 目录将恢复库和归档映射到检查器期望的文件布局，复用原始报告。10 个小时行数及冷热聚合哈希一致，新增日志 192000 条、完整链路 24000 条、Span 192000 个。恢复库热日志、链路和 Span 的持久化槽位与可见行数差额均为 0。
- 上述五项 HTTPS 回归通过，强停、WAL 重放与重复上报核对 4896 条。关库校验、备份、构建与其他校验并行时有明显 I/O 等待，分段清理首次等待重启后合并超时，跨语言演示首次等待库存服务启动超时。恢复校验结束后在原盘用原程序和原超时串行复测，两项均通过。分段清理延后 25 万行，迟到、强停、冷热重叠及重合并通过。Node、Python 各经两级 Java，分别 8 个 Span，分布均为 2 / 3 / 3，EXIT / ENTRY、JDBC 和时间顺序通过。OTLP 迟到子节点刷新通过。
- 隔离实例真实 500 的 Trace ID 为 `f9cd4c7e3f2761923474d8a390d9a61f`，Span ID 为 `d115506ff6bc3462`，异常栈 4096 字符、请求日志 1 条、应用 ERROR 1 条。M1、慢请求、指标和进程检查通过。

**内置盘对照仍未通过归档门槛**　沿用相同夹具、命令、二进制和限值，数据库、归档及审计一起放在内置盘独立临时目录，结果副本为 `logs/p11/internal-result.json`。辅助低速探测首次等待启动超时，在主负载首次进度输出前重新挂起等待，完成 560 轮固定及变化 ID 对照。内置盘这一轮的启动与外接盘恢复、构建重叠，程序仍从外接盘加载，服务就绪耗时达 101.44 秒。早期负载与部分隔离复测存在重叠。两次运行的后台活动不同，无法从单轮差异推出设备本身的性能增益。

| 指标 | 外接盘 | 内置盘 |
| --- | ---: | ---: |
| 时长（秒） | 600.204 | 600.065 |
| 成功搜索次数 / QPS | 1088925 / 1814.26 | 1231217 / 2051.81 |
| 检索 P95 全程 / 归档（ms） | 47.84 / 68.52 | 41.64 / 45.36 |
| 链路 P95 全程 / 归档（ms） | 8.08 / 10.74 | 6.85 / 7.40 |
| 后台检查点次数 / 最大耗时（ms） | 10 / 1290.73 | 8 / 34.00 |
| 全程日志 / Span P99（ms） | 125.06 / 134.99 | 42.16 / 52.17 |
| 最慢一分钟日志 / Span P99（ms） | 719.72 / 720.08 | 51.75 / 62.96 |
| 归档合并日志 / Span P99（ms） | 74.21 / 109.03 | 163.50 / 157.75 |
| RSS 四阶段最大值（MiB） | 466.83 | 487.48 |

内置盘搜索全部成功，写队列峰值 3，末值 0，失败、回滚、拒绝及延期均为 0。并发阶段 RSS 峰值 475.30 MiB，空闲阶段达到 487.48 MiB。全程和每分钟都达标，三次归档每路分别 31、28、25 批，日志 / Span P99 依次为 163.50 / 157.75、46.22 / 41.04、26.35 / 42.37 ms。最慢日志请求位于第一次发布前，与记录的检查点无交集。两次正式报告的验收脚本都返回非零。第二轮关库逐小时哈希、增量计数和 1248797 行审计解析均通过。两侧的业务流量都由默认租户承担，双租户隔离另测。

**诊断轮和未完成项**　两轮长测完成后，给固定速率压测器增加线程唤醒、报文准备、客户端调用及垃圾回收重叠计时，仍按计划时刻至回执计算门槛。内置盘复用上述参数，仅将固定负载改为 `--fixed-seconds 150 --tier-interval 35`，使用打包版本，不附加独立低速探测。结果副本 `logs/p11/diagnostic-result.json`，150.038 秒，284725 次成功检索，1897.68 QPS，峰值 462.64 MiB，合并归档日志 / Span P99 为 32.28 / 49.12 ms，三次归档及两个整分钟和末尾半分钟均低于 100 ms。仍有日志 1 批、Span 4 批达到 100 ms。第 135.5 秒双路最慢请求 148.310 / 146.336 ms，唤醒延迟 106.079 / 104.591 ms，准备 0.936 / 1.104 ms，HTTP 调用及客户端记账 41.295 / 40.641 ms，无已记录的长 GC 重叠。核对分项总和与原最慢批次一致。短测原脚本退出 0，固定 600 秒的离线验收工具按时长等条件正确拒绝短测。不能将短测原因追溯归因给两轮长测。

macOS arm64 本地包 `logs/p11/mini-apm-macos-arm64.tar.gz` 解包后四项 SHA-256 及外部压缩包校验通过。当前只适合受控试点。下一步将固定速率写入器与搜索负载分进程，在独立目标机按同一端到端口径复测，保留客户端调度延迟并区分写入等待与存储停顿。还需做 Linux 现场安装回滚、独立审计盘、长时多租户并发及异机恢复验收。

### 4.80 独立定时写入进程与归档尾延迟复测（2026-12-20）

**问题和改动**　4.79 的内置盘长测在首次归档超标，另一次诊断观察到压测客户端唤醒延迟超过 100 ms。本轮将两条固定速率写入流从 32 个搜索客户端所在的解释器移入同一个独立子进程。两路各使用四条 HTTPS 连接，提前握手并共享同一系统单调时钟起点，仍从计划时刻计时。查询读取跨进程共享的最新日志回执时间，保留可见性检查。逐路核对批次偏移、数目和 HTTP 回执。报告记录三个进程的 PID、写进程退出码、每次归档的唤醒、准备和调用分布。查询及 AIOps 场景仍在主进程，具体见设计 11.7.19。

**对照条件**　使用和 4.79 内置盘长测相同的 macOS arm64 收集端与 DuckDB 动态库。复制到内置盘专用新目录，四个包文件通过 SHA256SUMS，原始千万行夹具与测试源逐字节一致。测试库再从独立夹具复制。数据库、审计、冷归档本次也都在内置盘。计时阶段与上轮的后台活动不同。没有修改收集端提交、WAL、检查点或归档持久化行为。使用两个测试租户，业务负载仍由默认租户承载。日常 7072 服务未切换。

**命令**　在 `mini-apm/` 下执行。下方 `$work` 指本轮内置盘独立目录（本地 `logs/p12/work` 保存位置）。`$work/p12/long` 为本地启动包装，调用下列正式压测命令，并另起低速探测，交替验证重复和变化的 Trace ID。原始输出目录保留在本机，仅将去除凭据的性能指标写入文档。

```bash
work=$(cat logs/p12/work)
bin="$work/p12/mini-apm-collector"
out="$work/p12/full"
python3 scripts/benchmark-log-search.py --binary "$bin" --fixture "$work/tier6/rich.duckdb" \
  --tier-start-ms "$(cat "$work/tier6/start")" --application --hours 10 --window 10 --clients 32 \
  --segmented --span-writes --large-vocabulary --hint-hours 12 --unique-misses \
  --fixed-seconds 600 --tier-interval 165 --aiops --mixed-trace-ids --trace-cache-kib 1024 \
  --sample-blocks --duckdb-mb 512 --max-archive-write-p95-ms 100 --max-rss-mib 500 \
  --max-write-p99-ms 100 --max-archive-write-p99-ms 100 --max-minute-write-p99-ms 100 \
  --output "$out"
```

**短测**　先在独立输出目录运行 `--fixed-seconds 63 --tier-interval 15`，不加额外低速探测。三次归档每路各 26 批，合并日志 / Span P99 为 14.28 / 14.34 ms，最慢单批 22.18 / 22.96 ms，四阶段最高 RSS 453.09 MiB。通过短测后增加分阶段汇总与独立进程验收。对历史报告副本注入 PID 重复、退出码异常、缺少阶段样本、单次归档 P99 达到 100 ms 和空闲 RSS 达到 500 MiB，均判定失败。历史单进程报告仍可沿用不要求分进程的检查方式。

**正式长测通过**　共 600.060 秒。查询进程 60278，写入进程 60338，收集端 60283。写入进程正常退出，双路各 6000 批，包含全部计划时刻。辅助低速探测另完成 560 轮、1120 次读取，合并 P95 为 1.33 ms，不并入下表。跨 UTC 整点后仍只运行了三次归档维护，共转冷 300 万行。各次分别为 26、27、27 批，合并每路 80 批，最近秩 P99 均为相应样本的最大值。

| 指标 | 上轮内置盘 | 本轮内置盘 |
| --- | ---: | ---: |
| 日志 / Span 全程写入 P99（ms） | 42.16 / 52.17 | 20.59 / 20.47 |
| 最慢一分钟日志 / Span P99（ms） | 51.75 / 62.96 | 24.69 / 24.79 |
| 归档合并日志 / Span P99（ms） | 163.50 / 157.75 | 37.90 / 37.97 |
| 第一次归档（ms） | 163.50 / 157.75 | 14.18 / 14.22 |
| 第二次归档（ms） | 46.22 / 41.04 | 37.90 / 37.97 |
| 第三次归档（ms） | 26.35 / 42.37 | 20.48 / 20.30 |
| 成功检索次数 / QPS | 1231217 / 2051.81 | 1288501 / 2147.29 |
| 搜索 P95 全程 / 归档（ms） | 41.64 / 45.36 | 39.90 / 41.86 |
| 链路 P95 全程 / 归档（ms） | 6.85 / 7.40 | 6.21 / 7.14 |
| 收集端 RSS 四阶段最大值（MiB） | 487.48 | 466.84 |

从起点依次划分 10 个一分钟窗口。每路每分钟 600 批，日志 P99（ms）为 18.09、17.49、18.44、19.74、17.89、20.22、24.69、20.96、21.04、17.53，Span 为 18.43、17.66、18.30、19.84、18.04、20.15、24.79、20.99、21.16、17.58。合并 12000 批的发包前延迟 P99 为 6.00 ms，上轮为 31.36 ms。最慢批次均位于第 384.2 秒，日志 / Span 分别 82.92 / 82.80 ms，无单批达到 100 ms。后台检查点 9 次，最长 49.72 ms，计时期间额外索引检查点 0 次。四阶段采样 RSS 分别为 338.59、381.67、466.84、450.22 MiB。队列峰值 3，最后 0，写入失败、拒绝、回滚、归档失败和容量保护触发均为 0。

**复核命令与结果**　以下均通过。分进程专测在新实例核对 640 条日志、80 条完整链路及 640 个 Span，验证已确认记录可见，随后单独中断写入子进程，检查拒绝残缺报告和进程回收。关库核验 10 个小时的冷热行数和哈希一致，新增 192000 条日志、24000 条完整链路及 192000 个 Span。审计 1306163 行可解析，1306101 个唯一完成事件，62 组管理请求配对。Rust 格式、Clippy 及 81 项单测通过。正式报告副本为 `logs/p12/result.json`，离线判断见 `logs/p12/gate.json`。

```bash
python3 scripts/check-mixed-result.py --require-split "$out/result.json"
python3 scripts/check-split-writer.py --binary "$bin" --output "$work/p12/contract"
python3 "$work/p12/validate-audit.py" full
java -Xmx128m --class-path logs/tier6/duckdb.jar scripts/fixtures/VerifyLogMix.java \
  logs/tier6/rich.duckdb "$(cat logs/tier6/start)" "$out"
bash logs/p11/test
```

**范围**　本轮控制的是收集端进程采样峰值，未包含负载发生器，不能排除采样间隔之间的瞬时峰值。分进程减轻了压测端调度干扰，未证明外接盘曾出现的长检查点已经消失。下一步应在目标存储上复验多租户持续写入与长时间归档。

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
