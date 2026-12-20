# mini-apm 设计文档（本地验证版）

> v0.6。M0–M4、M7、M8 已完成并通过本地验证；M5 容错已验证，开销仍在验收，M6 待实施；M9-1/M9-2（DuckDB 依赖与持久化实现）已完成并通过真实请求和重启恢复验证，本机源码已有 M9-3 迁移/查询和 M9-4 页面，完整验收待补。实施进度以 `progress.md` 为准。v0.2 增加多语言支持，v0.3 确定 DuckDB 存储和链路页面升级方案，v0.4 补充跨服务链路聚合、JVM/多运行时指标和进程联动展示设计，v0.5 按参考界面明确 Call Tree/Call Map 与节点工作区布局。v0.6 增加第 12 节告警事件生命周期。

## 1. 目标

在一台机器上跑通 Java APM 探针的完整链路：**注入 → 字节码增强 → 采集 → 上报 → 展示**。过程中对照博睿探针的做法，逐个验证关键机制，并做出自己的取舍。

“先本地”的含义：探针、演示应用、收集端都在本机运行，配置来自启动参数和本地文件，没有平台下发。Linux 下的自动注入放到后面的里程碑，在 WSL 里验证。

第一期范围：

- Java 探针：`-javaagent` 注入、ASM 字节码增强、三类埋点（HTTP 入口、JDBC、HTTP 出口）、异常采集、JVM 指标、跨进程链路传播、采样、进程内缓冲与批量上报。
- 收集端：接收、存储、查询 API、单页 Web 展示。
- 演示应用：两个 Spring Boot 服务加 H2 数据库。
- 多语言探针：Node.js（`--require` 钩子，零依赖）和 Python（`sitecustomize`，零依赖）各一个，与 Java 探针共用数据模型、traceparent 传播和收集端。
- 多语言演示：一个 Node 服务（8083）和一个 Python 标准库服务（8084），与 Java 服务形成跨语言调用链，同一 traceId 可查。

不在第一期范围：平台配置下发、Go（需编译期注入或 eBPF）、.NET（远期）、容器与 eBPF、脱敏与加密、堆转储和线程 dump 任务、持续剖析、诊断控制台。其中几项列在 8.2 的可选扩展里。

## 2. 本机环境（已核实）

| 项 | 现状 |
|---|---|
| JDK | 17.0.10，`JAVA_HOME` 已配置 |
| Maven | 3.8.1。公网仓库和 `maven.csair.com` 不通，内网 Nexus 需要认证，只能离线构建 |
| 离线可用的依赖 | ASM 9.7.1、Spring Boot 3.4.6（只有 BOM `spring-boot-dependencies`，没有 `starter-parent`）、H2 2.3.232、Jackson 2.18.4 三件套、protobuf-java 3.25.5、MySQL 驱动 9.1.0 |
| 本地没有的 | Disruptor、JMH、Gson、snappy；`maven-shade-plugin` 只有 POM 没有 jar |
| WSL | Ubuntu 22.04（glibc 2.35）在运行，里面没有 gcc 和 Java；apt 的几个国内镜像可达 |
| 其他 | 没有 Docker；有 Node |

离线构建约定（已实测，能打出 Spring Boot 可执行 jar）：

- 命令固定为 `mvn -o -llr ...`。本地仓库里的包带有来源仓库标记，不加 `-llr` 时离线模式会拒绝使用。
- 插件版本全部显式固定：compiler 3.11.0、resources 3.3.1、surefire 3.2.3、jar 3.4.1。
- Spring Boot 用 `spring-boot-dependencies:3.4.6` 做 BOM 导入，`spring-boot-maven-plugin` 显式写 3.4.6。

## 3. 和博睿方案的对照

| 关注点 | 博睿的做法 | 本项目的做法 | 原因 |
|---|---|---|---|
| 注入 | `ld.so.preload` 预加载 loader，劫持 `JNI_CreateJavaVM`，往 JVM 参数里插 `-javaagent` | 第一期直接用 `-javaagent`；M6 在 WSL 里复刻 loader | Windows 没有 `ld.so.preload`；先做探针本体，再验证自动注入 |
| 字节码增强 | 每个框架版本带一份改过的类来替换原类，另有少量 JDK 类增强 | ASM 方法织入，统一的埋点模型 | 替换类和框架版本强绑定，要维护大量类副本；织入只需声明类名和方法 |
| 引导 | `bonree.jar` 引导壳，独立类加载器加载 `agent.jar`，`datastore.jar` 挂到 bootstrap | 同样的三段式：引导 jar、agent 类加载器、桥接 jar 挂 bootstrap | 隔离探针类，避免和应用依赖冲突；增强 JDK 类需要 bootstrap 可见的桥接 |
| 配置 | 平台下发 | 启动参数加本地配置文件 | 先本地 |
| 采集 | 二十多种消息 | 先做四种：调用链、指标、事件、进程注册信息 | 最小闭环 |
| 传输 | protobuf 加 `PbMsg` 消息头，POST `/upload` | JSON 加 gzip，POST；消息头放在 HTTP 头里；预留 protobuf | 没有 `protoc`，JSON 调试方便 |
| 诊断控制台 | 内嵌 Arthas 式工具 | 不做 | 安全面大，不是第一期目标 |
| 多语言 | 每种语言独立探针目录（python/nodejs/php/…），loader 统一注入 | Node 用 `--require` 猴子补丁、Python 用 `sitecustomize`，均零依赖 | 本机离线装不了 npm/pip 包；标准库猴子补丁无需外部依赖即可完成 http 收发埋点 |

## 4. 总体架构

```
┌──────────────────── demo-order (8081) ─────────────────────┐
│  Spring Boot │ H2 │ HttpURLConnection ──► demo-stock (8082)│
│        ▲ 被增强的方法调用 bridge                            │
│  ┌──── mini-agent（AgentClassLoader 加载）─────────────┐    │
│  │ Transformer(ASM) │ TraceContext │ 指标采样 │ 导出器  │    │
│  └──────────────────────┬───────────────────────────────┘    │
└─────────────────────────┼────────────────────────────────────┘
                 HTTP POST（gzip JSON）
                          ▼
          mini-collector (7070)：存储 / 查询 API / Web 页面
```

| 进程 | 端口 | 作用 |
|---|---|---|
| mini-collector | 7070 | 接收数据，提供查询 API 和页面 |
| demo-order | 8081 | 演示应用：下单，查 H2，调用 demo-stock |
| demo-stock | 8082 | 演示应用：扣库存 |
| node-demo | 8083 | Node.js 演示服务：调 demo-order，由 mininode 探针埋点 |
| py-demo | 8084 | Python 演示服务：调 demo-order，由 mini_python 探针埋点 |

## 5. 模块设计

### 5.1 引导与类加载

启动方式：`java -javaagent:<agent 目录>/mini-bootstrap.jar=demo-order -jar app.jar`，第一个参数是服务名，其余配置读 `<agent 目录>/agent.conf`。

`AgentEntry.premain` 做四件事：

1. 解析参数，从自身 jar 的位置推导 agent 目录。
2. `instrumentation.appendToBootstrapClassLoaderSearch(bridge.jar)`。
3. 创建 `AgentClassLoader`，父加载器是 platform 加载器，只加载 `agent/` 目录下的 jar。
4. 反射调用 agent 核心的 `Agent.premain`。这一步放在带超时的线程里，超时只记日志，不阻断应用启动。

引导 jar 的 MANIFEST 需要三个属性：`Premain-Class`、`Can-Redefine-Classes: true`、`Can-Retransform-Classes: true`。

### 5.2 桥接层

为什么需要：被增强的 JDK 类（如 `HttpURLConnection`）由 bootstrap 加载器定义，看不到 agent 类加载器里的类，织进去的调用只能指向 bootstrap 可见的类。

内容是一个只有静态方法的 `Bridge` 加一个回调接口。实现类在 agent 里，通过 bridge 中的静态持有者注入。

两条硬规则：

- bridge 没初始化或内部抛异常时静默返回空句柄，不能影响宿主。
- 导出线程发起的 HTTP 调用不再被埋点（线程内重入标记），避免递归。

### 5.3 字节码增强

埋点声明包含：类名、方法名（可选方法描述）、对应的拦截器、开关。

织入模型是 enter/exit，织入后的方法长这样：

```java
// 原方法
protected void service(ServletRequest req, ServletResponse res) { /* 原逻辑 */ }

// 织入后（示意）
protected void service(ServletRequest req, ServletResponse res) {
    Object span = Bridge.enter("http-server", this, new Object[]{req, res});
    try {
        /* 原逻辑 */
        Bridge.exit(span, null);            // 每个 return 指令前
        return;
    } catch (Throwable t) {
        Bridge.exitWithError(span, t);      // 记录后原样抛出
        throw t;
    }
}
```

实现上的四个要点：

- 拦截器访问应用类的字段和方法一律用反射。agent 类加载器看不到应用的类，直接强转会失败。
- `ClassWriter` 开 `COMPUTE_FRAMES`，并重写 `getCommonSuperClass`，用目标类的加载器去解析。默认实现会用 agent 的加载器解析，看不到应用类时转换会失败。
- 对启动时已经加载的 JDK 目标类，调用 `retransformClasses`。
- 配置了 `dump.dir` 时把增强后的字节码落盘，方便用 `javap -c` 检查。

第一期的埋点：

| 类型 | 目标 | 采集内容 |
|---|---|---|
| HTTP 入口 | Tomcat `StandardEngineValve.invoke`，通用入口为 `jakarta.servlet.http.HttpServlet.service` | URL、方法、同步响应状态码、耗时、异常和 `traceparent` |
| JDBC | H2、PostgreSQL 和 MySQL 驱动中已列入 Pointcuts 的 Statement 和 PreparedStatement 方法 | SQL 模板摘要、耗时、影响行数、错误状态、驱动类型和可选实例别名，见第 11.7.7–11.7.8 节 |
| HikariCP（可选） | `com.zaxxer.hikari.pool.HikariPool.getConnection(long)` | 连接池采样与获取统计，仅慢获取和失败创建链路节点，见第 11.8.6 节 |
| HTTP 出口 | `sun.net.www.protocol.http.HttpURLConnection` 的 `getInputStream` 和 `getOutputStream`，与博睿增强的是同一个类 | URL、方法、状态码、耗时、异常；连接前注入 `traceparent` |

JDBC 第一期不统计查询返回的行数，那需要包装 `ResultSet`，放到扩展里。

Tomcat 在请求级 Valve 完成时收集同步响应状态，覆盖 Servlet 抛错后由容器设置的 500。Servlet 拦截保留首次异常和 cause 堆栈，错误页分发复用原请求的上下文。通用 Servlet 回退遇到异常且响应尚未提交时省略状态码。异步 Servlet 完整生命周期待支持。请求属性 `mini.apm.trace_id` 和 `mini.apm.span_id` 可供访问日志关联。

启用 `log.correlation.enabled` 后，Java 探针在同步 Servlet 调用期间通过应用类加载器访问 SLF4J MDC，以相同字段写入关联 ID。正常返回和异常退出均恢复进入调用前的 MDC 值。Rust Collector 接收从结构化日志提取的有界 ERROR 事件，按 `(trace_id, span_id, event_id)` 去重。请求日志和应用日志通过独立接口与同一 Span 关联。

### 5.4 调用上下文与采样

- Java 同步请求按线程维护当前节点和调用方引用。节点按进入顺序加入同一张列表，根节点结束时清理线程上下文。按列表顺序写出 JSON，避免深链递归。ID 用 JDK 17 HexFormat 固定宽度编码，标签按插入顺序更新同名值。
- 每个 Java 本地请求最多记录 `trace.max.spans` 个节点，默认 256，根节点计入。JDBC、HTTP、HikariCP 共用限额。达到上限后省略新节点，未创建 HTTP EXIT 时探针不注入新的父 ID。HTTP 方法和 URL 分别最多记录 64 和 4096 个 UTF-16 代码单元。
- 采样命中后，按单条可用的 UTF-8 字节上限为截断标记和闭合符预留 128 字节。超过限制时保留根和可完整写出的节点前缀，根标签 `mini_apm.spans.dropped` 标记合计省略数，`mini_apm.spans.limit` 记录节点上限。截断可能使下游缺失上游出口，根本身过大或队列容量不足时仍可整条丢弃。
- traceId 是 32 位十六进制，spanId 是 16 位。
- 跨进程用 W3C 的 `traceparent` 头，入口提取，出口注入；下游的直接父节点是本次 EXIT span，不是调用方的 ENTRY span。
- Java、Node.js、Python 都以“单调钟 + 启动偏移”生成 epoch 微秒时间戳，共用瀑布图时间轴，同时避免系统校时影响耗时。Java 在启动时用 `Instant.now()` 和单调钟取样区间的中点校准偏移。
- Servlet 入口通过 `ClassValue` 按实际请求类缓存方法句柄，按方法名和参数类型查找 HTTP 方法、路径、父 ID、请求属性与异步状态，不链接应用的 Servlet API。属性访问失败时单独降级。HTTP 出口直接调用 JDK 的 `HttpURLConnection`，已连接的请求无法再注入请求头时仍记录出口耗时。
- 同一同步请求中的 JDK HTTP 连接按弱引用关联到出口。第一次 `getOutputStream()` 前创建 EXIT 并注入父 ID，返回输出流后业务仍在原调用上下文中。读取响应时复用该 EXIT，重复取流不重复创建节点。未读响应时不强制获取状态码，在入口结束时标 `mini_apm.incomplete`。没有写入的连接在首次读时创建 EXIT。导出和读取状态码期间抑制重入。[写入出口验收](production-ingest.md#java-http-请求体与链路传播)
- 采样在入口 span 结束时决定：错误或耗时超过 `slow.threshold.ms` 的全部保留，其余按 `sampling.rate` 抽取。这对应博睿 `traceMode` 的 THRESHOLD 和 SAMPLE 两种模式。

### 5.5 指标与事件

指标每 `metric.interval.ms` 采一次，默认 5 秒：

| 指标 | 来源 |
|---|---|
| 堆和非堆的 used、committed、max | `MemoryMXBean`、`MemoryPoolMXBean` |
| 各个 GC 的次数和累计耗时 | `GarbageCollectorMXBean` |
| 已加载类数 | `ClassLoadingMXBean` |
| 线程数、死锁线程数 | `ThreadMXBean`，线程数超过阈值时跳过死锁检测（死锁检测很重，博睿有同样的限制） |
| 进程 CPU 使用率 | `com.sun.management.OperatingSystemMXBean` |

事件有两类：入口抛出的异常，探针自身的状态变化（启动、丢数计数）。

进程注册信息在启动时上报一次：主机名、PID、服务名、环境、JDK 版本、最大堆、探针版本、JVM 启动参数。启动参数里名字含 password、secret、token、key 的值做掩码。**不上报系统属性和环境变量**，这一点和博睿不同。

### 5.6 缓冲与导出

- Java 探针按条数和未压缩 UTF-8 字节数限制待导出的数据。默认 8192 条，字节上限按最大堆的 1/32 取值，最低 256 KiB，最高 8 MiB。编码前先预留额度，等待、已取出、正在发送和重试中的报文共用额度，完成后逐条释放。单条不超过 1 MiB 和队列字节上限两者中的较小值。额度只覆盖报文，不含采集中的 Span、构造 JSON 的临时对象、压缩和网络开销。
- 为根 Span 命中错误或慢请求条件的链路预留 1/8 的字节和条数（向下取整）。普通链路及其他上报只可使用剩余部分。单队列按入队顺序发送，满时新报文会被丢弃并计数，不等待空位。错误和慢请求仍受总容量、单条大小、发送失败和停机期限限制。
- 单个后台线程收到报文即唤醒，空闲时按 `flush.interval.ms` 的一半检查。一次最多取 `batch.size` 条，默认 200，收到支持合批的响应后，将相邻链路压入同一个 gzip 流。默认不等待凑批。可设置 `trace.batch.wait.ms`，从第一条入队起限时等待。错误、慢请求、其他报文、半满或关闭提前唤醒导出线程。非链路报文仍逐条发送。重试复用压缩结果。最多发送 3 次，前两次失败后分别等待 200 和 400 ms，耗尽后再等 600 ms 才处理下条。停机封闭入口，后台线程尽力发送，关闭钩子最多等待导出线程 1500 ms，超期不保证送达。
- 业务线程不写队列压力日志。指标线程提供计数，最多每 30 秒打印一次新增丢弃的汇总。参见[探针内存与断连验收](production-ingest.md#java-探针内存与断连验收)。反射缓存用 `ClassValue` 按实际类隔离命中和未命中，避免热部署时复用旧应用的方法和字段。HTTP 出口读取状态码后即解除 Span 对连接的引用。
- Rust 内嵌收集端在 `POST /v1/traces` 成功后返回 `X-Mini-Trace-Batch: 1`。Java 仅在收到声明后使用同名请求头发送 2–64 条链路的 JSON 数组，解压后最多 256 KiB。每条独立校验、SQL 归一化，队列按原文和归一化后的较大值计费。整批进入既有租户写事务。Java 收集端、旧服务和 Quack 默认接收单条。降级和错误处理见[协议说明](production-ingest.md#java-探针内存与断连验收)。
- 探针依赖只有 ASM。配置用 properties 格式，序列化用自写的小型 JSON 写出器。

### 5.7 收集端

实现用 JDK 自带的 `com.sun.net.httpserver.HttpServer` 加 Jackson，不引入 Web 框架。

当前已验证实现的存储：`data/mini-apm.duckdb`，由单写队列批量事务写入 DuckDB，查询使用独立连接。四类数据幂等写入，重启后仍可查询；原 JSONL 不默认双写、不自动加载，只读迁移在 M9-3 实施。M9-1/M9-2 已通过真实请求和重启恢复验证，详细进度见第 11 节和 `progress.md`。

| 接口 | 说明 |
|---|---|
| `POST /v1/traces`、`/v1/metrics`、`/v1/events`、`/v1/processes` | 接收上报，请求体是 gzip 压缩的 JSON |
| `GET /api/traces?service=&minDuration=&error=&limit=` | 调用链列表 |
| `GET /api/traces/{traceId}` | 单条调用链的全部 span |
| `GET /api/metrics?service=&limit=` | 当前实现按服务取最近指标快照；M9 增加实例和时间筛选 |
| `GET /api/processes` | 进程列表 |
| `GET /api/events?limit=` | 事件列表 |
| `GET /` | 页面 |

页面是一个 HTML 文件，原生 JS 加 SVG，不依赖外部 CDN（外网不通）：

- 服务和实例列表
- 调用链列表，可按“只看错误”和最小耗时过滤
- 调用链详情：瀑布图，点开 span 看 SQL、标签、异常信息
- JVM 指标折线图

### 5.8 演示应用

两个 Spring Boot 3.4.6 服务，各自带一个内存 H2：

- `demo-order`：`GET /api/orders/{id}` 查订单，再调 demo-stock 扣库存。带 `?fail=1` 时抛异常，带 `?slow=1` 时停 800 毫秒。另外提供一个 `/agent/check` 接口，用来验证类隔离。
- `demo-stock`：`GET /api/stock/{id}` 更新库存。

两个服务都带探针启动。

### 5.9 多语言探针（M7/M8）

与 Java 共用收集端、数据模型和 traceparent 语义，差别只在注入与埋点手段：

| 语言 | 注入方式 | 入口埋点 | 出口埋点 | 上下文 |
|---|---|---|---|---|
| Node.js | 代码首行 `require('mininode')` 或 `NODE_OPTIONS=--require`（对齐 loader 统一注入的思路） | 包裹 `http.createServer` 的 listener | 包裹 `http/https.request`、`get` 与原生全局 `fetch` | `AsyncLocalStorage` |
| Python | `PYTHONPATH` 指向探针目录，`sitecustomize.py` 自动加载 | 包裹 `BaseHTTPRequestHandler.handle_one_request`、`parse_request` 和 `send_response`，ASGI 3 可选 `TraceMiddleware` | 包裹 `http.client.HTTPConnection.request/getresponse`（含 urllib），可选 HTTPX 异步传输层 | `ContextVar` |

每个本地 HTTP 入口独立组装一个报文。即使上游已传入父 ID，也始终以当前 ENTRY 作为本地根。相同 traceId 的多次入口不会相互合并。Python 在成功解析本次请求头后提取父 ID，连接关闭时不生成空请求。HTTP 出口注入对应 EXIT 的 ID，入口结束时仍在执行的出口标为 `mini_apm.incomplete`。入口外的 HTTP 请求沿用独立 EXIT。采样在根完成时决定，默认全采，根出错或达到慢阈值时保留。每个本地请求默认最多 256 个节点，超过后不再为后续出口创建节点或注入新父 ID。按字节裁剪也可能造成跨服务链路不全。

ASGI 中间件只处理 HTTP，按协程保存请求上下文。线程池复制上下文时，共用一份有锁的节点列表。入口结束后释放列表，延迟执行的出口不会继续挂载。只记录应用成功发送的状态码，响应不完整或异常离开时标错。异常栈限最后 32 帧函数名与行号。Fetch 按一次调用计时，HTTPX 按一次传输计时，到响应头返回为止，不额外读取流。三条新增路径省略查询串。[异步接入与覆盖范围](production-ingest.md#nodejs-fetch-与-python-asgi)

两个探针使用同一组队列配置和指标名。每进程单路后台导出，未完成的原始 JSON 共用 8192 条和 2 MiB 的默认额度，普通报文最多使用各自额度的 7/8。Node.js 使用异步 gzip 和独立连接池，Python 使用守护线程，进程注册和运行时指标也通过队列发送。默认每 5 秒生成指标，链路无需等待指标定时器。支持与内嵌 Rust 端协商合批、失败重试和协议回退。见[多语言队列配置和验收](production-ingest.md#多语言探针队列与断连验收)。

远期：.NET 用 `DOTNET_STARTUP_HOOKS` 加 `EventListener` 订阅 `HttpHandlerDiagnosticListener` 与 `Microsoft.AspNetCore.Hosting` 事件源，可做到零织入；Go 需要 eBPF 或编译期注入，等 M6 在 WSL 里完成后再评估。

## 6. 数据模型与接口

消息头放在 HTTP 头里：`X-Mini-Version`、`X-Mini-Msg-Type`、`X-Mini-Seq`、`X-Mini-Encoding: gzip`。请求体示例：

```json
// 调用链
{
  "traceId": "4bf92f3577b34da6a3ce929d0e0e4736",
  "service": "demo-order", "instance": "host-123", "rootSpanId": "00f067aa0ba902b7",
  "spans": [{
    "spanId": "00f067aa0ba902b7", "parentId": null, "kind": "ENTRY", "component": "http-server",
    "name": "GET /api/orders/{id}", "startMicros": 1700000000000000, "durationMicros": 12500,
    "error": false,
    "tags": { "http.method": "GET", "http.url": "/api/orders/1", "http.status_code": 200 }
  }]
}

// 指标
{ "service": "demo-order", "instance": "host-123", "timestamp": 1700000000000,
  "metrics": [{ "name": "jvm.heap.used", "type": "gauge", "value": 1.2e8, "labels": {} }] }

// 事件、进程注册信息 结构类似，分别带 type、message 和
// 主机、PID、语言（language：java/nodejs/python）、运行时版本、JVM/解释器信息等字段
```

`agent.conf` 的主要配置项：

| 配置 | 默认值 | 说明 |
|---|---|---|
| `service`、`environment` | 启动参数、`local` | 服务名和环境 |
| `collector.url` | `http://127.0.0.1:7070` | 收集端地址 |
| `sampling.rate` | `1.0` | 采样率 |
| `slow.threshold.ms` | `800` | 慢请求阈值，超过则必留 |
| `metric.interval.ms`、`flush.interval.ms`、`batch.size`、`queue.capacity` | 5000、5000、200、8192 | 采集、空闲检查、每次取出条数（1–1000）与总条数（1–65536） |
| `trace.max.spans` | 256 | Java 每个本地请求的节点上限，含根，限制到 1–1024 |
| `trace.batch.wait.ms` | 0 | Java 合批额外等待上限，毫秒，限制到 0–100，仅协商成功后启用 |
| `queue.bytes` | 0 | Java 自动按堆规划，正数可调低，最低 65536 字节 |
| `dump.dir` | 空 | 填目录则落盘增强后的 class |
| `pointcut.http-server`、`pointcut.jdbc`、`pointcut.http-client` | `true` | 埋点开关 |

## 7. 工程结构与构建约定

```
mini-apm/
  pom.xml               # 聚合，固定插件版本，全部离线可构建
  bootstrap/            # mini-bootstrap.jar，只依赖 JDK
  bridge/               # mini-bridge.jar，挂到 bootstrap
  agent-core/           # 探针核心和内置埋点，只依赖 ASM
  collector/            # 收集端，依赖 Jackson
  demo/demo-order/
  demo/demo-stock/      # Spring Boot 3.4.6 + H2
  loader/               # M6：LD_PRELOAD loader 的 C 源码和 Makefile
  node-agent/           # M7：Node.js 探针（mininode.js，零依赖）
  python-agent/         # M8：Python 探针（sitecustomize + mini_python，零依赖）
  scripts/              # 组装、启动、压测、验证脚本
  docs/design.md
```

- 构建：`mvn -o -llr -DskipTests package`。
- 打包：shade 离线不可用，改用脚本把各模块产物组装成目录，运行时用 `-cp "x.jar;lib/*"`。
- 每个埋点配一个单元测试：对目标类做转换后加载执行，断言行为不变且埋点被调用。

## 8. 里程碑与验证

每个里程碑单独可验证，通过后再做下一个。

### 8.1 里程碑

| 里程碑 | 目标 | 验证方法 | 通过标准 |
|---|---|---|---|
| M0 工程骨架 | 聚合 pom 和六个模块能离线构建；两个演示应用和收集端能启动 | `mvn -o -llr package`；curl 三个端口 | 构建返回 0，`/api/orders/1` 和收集端页面正常 |
| M1 注入与隔离 | 引导 jar、agent 类加载器、bridge 挂载，先不做增强 | 带探针启动；访问 `/agent/check` | 日志出现探针加载信息；应用里拿不到 ASM 类；接口返回不变 |
| M2 数据通路 | 指标采集、导出器、收集端入库和查询 API | 访问 `/api/metrics`；停掉收集端 30 秒再启动 | 有指标序列；恢复后继续上报，丢弃数有记录 |
| M3 HTTP 入口 | 织入 `HttpServlet.service`，调用链列表和瀑布图 | 请求 `/api/orders/1` 和 `?fail=1`；`dump.dir` 加 `javap -c` | 页面出现调用链，含 URL、状态码、耗时；异常被标记 |
| M4 JDBC、HTTP 出口、跨进程 | 织入 H2 语句和 `HttpURLConnection`，传播 `traceparent` | 请求下单接口 | 同一条调用链里有入口、jdbc、http-client 三类 span；demo-order 和 demo-stock 的 span 在同一个 traceId 下 |
| M5 采样、容错、开销 | 采样、批量、重试、队列上限、自保护 | 采样率设 0.1 发 200 个请求；用压测脚本对比有无探针 | 慢和错的全部保留，其余约十分之一；P99 增幅小于 10% |
| M6 Linux 自动注入 | 在 WSL 里复刻 LD_PRELOAD loader | 见下 | 不带 `-javaagent` 启动也能加载探针；`java -version` 和 `javac` 不被注入 |
| M7 Node.js 探针 | mininode.js：http 收发埋点、traceparent、运行时指标、上报 | 启动 node-demo 后请求 8083，再查收集端 | 页面出现 node-demo 的进程和指标；8083 → 8081 调用的 span 入库（Java M4 完成后可验证同 traceId 贯通） |
| M8 Python 探针 | sitecustomize 自动注入、http.server/http.client 埋点 | 启动 py-demo 后请求 8084，再查收集端 | 同上，language=python |

业务 P99 验收使用无诊断的交替对照。另加 `--diagnostics` 时，仅在正式请求计时结束后写出请求时段，用同机 HotSpot 纳秒 GC 日志统计最慢 1% 请求与三端暂停的重叠。重叠代表时间相关性，保留全部样本计算 P99。见[开销复验](production-ingest.md#验证链路采样和业务开销)。

压测脚本自写（`scripts/LoadGen.java`，单文件直接运行，输出 P50 和 P99），因为 JMH 本地没有。开销目标（待实测校准）：探针初始化 1 秒内完成，常驻额外堆内存 32 MB 以内。

M6 的前置条件：在 WSL 里安装 `build-essential` 和 `openjdk-17-jre-headless`，需要你同意。设计要点：

- loader 导出同名的 `JNI_CreateJavaVM`，用 `dlsym(RTLD_NEXT, ...)` 拿到原函数。钩子里往 `JavaVMInitArgs.options` 插入 `-javaagent:...`，再调原函数。
- JDK 启动器是 `dlopen` libjvm 之后用 `dlsym` 找入口的，所以还要拦截 `dlsym`。博睿的 loader 同时导出了 `dlsym` 和 `dlopen`，应该就是为了覆盖这条路径，实现时两种入口都处理。
- 生效条件参照博睿：已带 `-javaagent` 时不重复注入；环境变量可禁用；`javac`、`javap` 这类工具不注入。
- 只用 `LD_PRELOAD` 环境变量的方式验证。`/etc/ld.so.preload` 会影响 WSL 里所有进程，默认不碰。

### 8.2 可选扩展

- 规则驱动的动态插桩：按类名、方法名下发规则，对已加载的类做 retransform。
- 线程 dump、类直方图任务。
- JMX 规则采集。
- JFR 持续剖析。
- protobuf 编码：手写 varint 编码器，消息头仿 `PbMsg`。
- 对照实验：用博睿的“替换驱动类”方式再做一遍 JDBC，比较两种方式的实现成本和兼容性。

## 9. 风险与对策

| 风险 | 对策 |
|---|---|
| 增强 JDK 内部类失败，或引发栈帧问题 | 转换器整体 try/catch，失败返回原字节码；bridge 全部兜底；先在 `dump.dir` 里验证；每个埋点可用配置关闭 |
| `COMPUTE_FRAMES` 解析不到应用类 | 重写 `getCommonSuperClass`，用目标类的加载器解析 |
| 探针自己的 HTTP 请求被再次埋点 | 导出不走 `HttpURLConnection`；加线程内重入标记 |
| Spring Boot 可执行 jar 的类加载器结构特殊 | agent 类加载器的父加载器是 platform，不依赖应用的类加载器；M1 就在可执行 jar 下验证 |
| 字节码增强改变业务行为 | 每个埋点配单元测试；演示接口做前后对比 |
| 需要新依赖 | 只用本地已有的依赖；确实需要时走内网 Nexus，要账号 |
| WSL 安装软件影响现有环境 | 只装编译工具和 JRE，放在 M6，做之前单独确认 |

## 10. 待确认

已按默认决策开始实施（2026-12-09）：本地 = 本机 Windows；演示应用 Spring Boot 3.4.6 + H2；工程位于工作区 `mini-apm/`；传输先 JSON；多语言按第 5.9 节纳入。

仍然开放的：

1. M6 需要在 WSL 里安装 `build-essential` 和 `openjdk-17-jre-headless`，做之前会再确认。
2. .NET（本机装有 dotnet）和 Go 的优先级：M7/M8 之后要哪个，或都先不做。

## 附：关于博睿细节的可信度

本文引用的博睿做法来自对安装包的静态分析。它的核心类名做过混淆，个别机制（比如替换类具体怎样生效）是推断，没有在 Linux 上实际运行验证过。

## 11. M9：DuckDB 存储与链路、指标页面

### 11.1 范围与决策

当前基线：

| 项 | 已实现行为 | 要解决的问题 |
|---|---|---|
| 存储 | M9-1/M9-2 已完成：默认 DuckDB，四类数据幂等写入、重启可查，不默认双写 JSONL | 原 JSONL 迁移、保留期、全量性能和并发验收仍待 M9-3/M9-5 |
| 链路列表 | `/api/traces` 只支持 `limit`，浏览器每 5 秒拉取最近 200 条 | 无法服务端筛选、翻页和按条件统计 |
| 错误过滤 | 浏览器对当前 200 条做前端过滤 | 结果不是全量数据中的错误链路 |
| 链路详情 | 原页面按开始时间平铺 span，显示耗时条和整段 JSON | 缺少父子层级、服务归属、独立 span 详情和可分享链接 |
| 指标展示 | 按服务取最近快照；单指标折线以点序号为横轴，最新值用表格平铺 | 缺少实例和时间筛选、真实时间轴、单位/图例/tooltip、多序列、GC 差分和缺测处理 |
| 进程展示 | 平铺进程注册字段 | 缺少数据活跃状态、实例详情和到对应指标/链路的跳转 |
| 依赖 | DuckDB JDBC `2.0.1.0` 已校验并进入本机 Maven 缓存和显式组装清单 | 其他环境仍需按同一来源和哈希准备离线构件 |

已经确定：

- 收集端默认内嵌 **DuckDB**，数据库文件为 `data/mini-apm.duckdb`。隔离试点可显式选择 Quack，由独立 DuckDB 进程独占数据文件和 WAL。
- traces、spans、metrics、events、processes 都迁入 DuckDB；链路存储和页面优先，链路、指标和进程展示均纳入 M9-4，其他类型保持现有上报协议与查询响应结构。
- 原 JSONL 文件只作为一次性迁移来源和备份，迁移时不修改、不删除。
- 收集端继续使用 JDK HttpServer + Jackson；页面继续单 HTML、原生 JavaScript + SVG，不引入前端框架或 CDN。
- M9-1/M9-2 已完成：当前代码默认使用 DuckDB，四类数据重启后可查询；本机已有 M9-3 导入器、查询 API 和 M9-4 页面源码，M9-5 全量验收待完成，实际进度以 `progress.md` 为准。

不在 M9 范围：平台配置下发、用户权限、多租户、分布式数据库、自动数据删除、全文检索所有 span、 protobuf 传输改造。

### 11.2 模块边界与配置

实施时把“HTTP 协议、存储、页面”分开：

- `CollectorMain`：只负责路由、参数校验、JSON/gzip 解码和状态码，不拼 SQL。
- `TelemetryStore`：提供链路写入/查询、指标、事件和进程的存储边界，返回 DTO，不让路由层依赖 JDBC 类型；当前已覆盖旧行为所需方法，后续扩展条件查询。
- `MemoryJsonlStore`：M9-1 验证过的旧内存环形缓冲 + JSONL 实现，只在显式调用 `Store.memoryJsonl` 时使用，不再是默认存储。
- `DuckDbStore`：当前默认实现，负责 schema 初始化、单写队列、批量事务、幂等写入和旧行为查询，不依赖 HTTP 类型；游标查询和 JSONL 迁移在 M9-3 扩展。
- `Store` 是旧 JSON 字符串接口的适配层，默认把路由委托给 `DuckDbStore(data/mini-apm.duckdb)`，避免一次性改动所有路由。
- 内嵌 SQL 使用 JDBC 参数绑定。Quack PoC 使用同一批固定 SQL 模板，对动态值按类型编码。字符串统一用 UTF-8 十六进制表达式，整数、浮点数、布尔值、空值按各自类型生成。

初始配置（均为本地默认值，实施后按实测调整）：

| 配置 | 默认值 | 说明 |
|---|---|---|
| `storage.file` | `data/mini-apm.duckdb` | DuckDB 文件路径 |
| `storage.write.batch.size` | `500` | 单批最大消息数 |
| `storage.write.flush.ms` | `200` | 未满批时的最大等待 |
| `storage.write.queue.capacity` | `10000` | 写入队列上限，防止无限占用内存 |
| `storage.query.limit.default` | `50` | 链路列表默认页大小 |
| `storage.query.limit.max` | `500` | 单页最大条数 |

依赖使用已验证的 `org.duckdb:duckdb_jdbc:2.0.1.0`，主 jar 大小 81,315,067 字节，官方 SHA-256 为 `3f55cea5cac918c8b4f0519be019f2323fffbdc482dfcd5f73f54189ba9ad5ce`，驱动 class major 为 52（Java 8，可由 JDK 17 加载），包含 `libduckdb_java.so_windows_amd64`。构件已进入 Maven 实际仓库 `D:/maven/repository` 和 `$HOME/.m2/repository`，并由 `scripts/build.sh` 显式复制到 `collector/target/lib`；真实 JDBC 查询与离线构建均已通过。

### 11.3 数据模型

所有表由收集端启动时按 `schema_meta` 中的版本初始化或迁移。时间单位保持明确：链路的 `*_micros` 是 epoch 微秒，指标和进程的 `*_ms` 是 epoch 毫秒。

| 表 | 粒度与主要字段 | 唯一性/查询约定 |
|---|---|---|
| `schema_meta` | `schema_version`、`updated_at` | 单行记录当前 schema 版本 |
| `traces` | 每个服务上报的一条 trace 对象：`trace_id`、`service`、`instance`、`root_span_id`、`root_name`、`start_micros`、`duration_micros`、`error`、`span_count`、`ingested_at` | 主键 `(trace_id, service, instance, root_span_id)`；同一 traceId 可有多个服务摘要 |
| `spans` | 单个 span：`trace_id`、`service`、`instance`、`root_span_id`、`span_id`、`parent_id`、`kind`、`component`、`name`、`start_micros`、`duration_micros`、`error`、`tags_json` | 主键 `(trace_id, service, instance, span_id)`；详情按 `trace_id` 取全部服务的 span |
| `metrics` | 扁平化指标点：`service`、`instance`、`language`、`timestamp_ms`、`metric_name`、`metric_type`、`value`、`labels_json`、`labels_hash`；`language` 用于兼容旧查询响应 | 以服务、实例、时间、指标名和标签哈希去重；按服务、指标名、时间查询 |
| `events` | `event_id`、`service`、`instance`、`timestamp_ms`、`event_type`、`message`、`payload_json` | `event_id` 由规范字段和载荷哈希生成，重试不重复插入 |
| `processes` | `service`、`instance`、`language`、`pid`、`host`、`runtime`、`started_at_ms`、`last_seen_ms`、`payload_json` | 主键 `(service, instance)`；重复注册更新最后见到时间和完整载荷 |
| `migration_state` | 来源文件、已提交位置、导入计数、完成时间、来源指纹 | 支持中断后继续，重复执行不重复入库 |

设计约束：

- `root_span_id` 直接取上报消息的 `rootSpanId`，不再用“第一个没有 parentId 的 span”猜测摘要根节点。
- `tags_json`、`labels_json`、`payload_json` 保存合法 JSON 文本，常用筛选字段必须单独列化，第一版不对任意 JSON 字段建索引。
- 指标序列由 `metric_name + labels_hash` 区分；标签规范化后计算哈希，展示时仍保留原始 `labels`，不能只靠指标名合并不同 GC 收集器。
- 进程的 `last_seen_ms` 由该实例任一合法数据上报成功提交后更新，打开页面不算心跳；它只表示“最近收到数据”，不能直接证明进程仍存活。
- trace 对象与它的 spans 在同一事务写入；不依赖外键保证跨服务数据完整性。
- 主键负责上报重试去重。同一个 span 的重复内容执行幂等写入，不追加副本；冲突内容不同时记录写入错误，不静默覆盖成混合状态。
- 首批逻辑索引为链路摘要时间、span 的 traceId、指标的服务/指标名/时间。是否增加组合索引由真实查询计划和性能测试决定，不预先堆索引。

### 11.4 写入、读取与生命周期

- 上报请求完成 JSON 校验后进入有界写队列。写线程复用 JDBC 语句，默认合批等待由 200 ms 调为 10 ms，每批默认最多 500 个任务。
- 调用方等待本批提交结果，**提交成功才返回 HTTP 200**。参数错误返回 400，解压后超限返回 413，队列满、写入超时或数据库不可用返回 503。503 带 `Retry-After`；网络超时后的重试依赖原上报 ID 幂等。
- 数据库异常导致整批回滚；格式错误尽量在入队前定位到具体消息并返回 400，避免一个坏消息反复阻塞整批。只有完整提交的 trace 才对查询可见；后续如允许跳过坏消息，必须同时提供可统计的拒绝计数。
- 查询使用独立连接，只读取已提交事务，不用当前 `Store` 的全局 `synchronized` 包住所有读写。
- 启动时完成 schema 检查。内嵌模式由 Collector 持有数据库文件锁，Quack 模式由独立的存储进程持有文件锁。
- 正常停止时先停止接收新请求，再 flush 写队列、提交最后事务并关闭连接。生产参数、WAL、单实例持久卷和恢复步骤见 [收集端生产参数](production-ingest.md)。
- 定时保留默认关闭。可按客户要求通过 `MINI_RETENTION_HOURS` 启用，启用前验证留存、磁盘使用和备份。
- Quack PoC 使用独立读写会话。连续遥测按表合成 `VALUES` 批，通常每段最多 1,000 行和约 256 KiB SQL 文本，单行超出分段目标时单独发送。单个遥测请求解压上限为 1 MiB。多张表和分段一起提交，由相同主键和内容检查保证重复上报幂等。存储断开后丢弃失败会话，下次请求重新连接，收到 503 的上报方按原 ID 重试。启动和运行方式见 [Quack 试点](production-ingest.md#quack-试点)。
- Rust Collector PoC 与 Java Collector 共用探针 HTTP 契约、DuckDB 表结构和控制台 HTML，独立配置端口和数据目录。内嵌模式通过 `duckdb-rs` 在同一个 DuckDB 实例上创建读写连接，启动时核实 traces 和 spans 的主键。两者匹配时先在一个事务中用 Appender 直接写两表。若追加失败，回滚后整批回到临时表做逐字段及 JSON 内容比较，相同数据跳过，冲突返回 503。其他报文随同一事务提交，提交失败不自动重放。缺少主键时仍使用临时表。单实例心跳用带参数的 UPDATE。Quack 使用两条独立会话和分段 SQL，失效会话在下一次读写时恢复。Rust 另外限制并发解压和队列中待处理遥测的解压字节数，保持原有提交确认和 503 重试语义。见 [Rust Collector 试点](production-ingest.md#rust-collector-试点)。

### 11.5 JSONL 一次性迁移

提供独立的本地导入入口，默认在收集端停止时运行：

1. 打开目标 DuckDB 并执行 schema 初始化。
2. 顺序读取 `traces.jsonl`、`metrics.jsonl`、`events.jsonl`、`processes.jsonl`，原文件只读。
3. 按现有上报结构转换为第 11.3 节的记录，使用与在线写入相同的校验和幂等逻辑。
4. 每批提交后记录来源位置；坏行记录文件名、行号和原因，计入失败报告，不能让一个坏行截断整个导入。
5. 结束后输出每类“读取、成功、去重、失败”计数，并抽样比对 traceId、span 数和指标点数。
6. 校验通过后再以 DuckDB 启动收集端。原 JSONL 保留，不设置运行时双写。

如果导入中途失败，修复后从 `migration_state` 继续；如果需要全量重来，使用一个新的空数据库文件，而不是删除原 JSONL 或未经确认删除现有 DuckDB。

### 11.6 链路查询 API

Rust 内嵌收集端按租户复用有界读连接池，SQL 与响应编码在阻塞线程上执行。链路列表先按筛选条件和游标排序选取最多 `4 × (limit + 1)` 个候选片段，再从候选链路的全部片段确定根节点。只有根节点落在候选集的链路才进入结果页。候选查询只取相关 Trace ID 的 Span，保留根节点匹配和错误判定所需列，供选根与页内统计复用。参与服务数按同一 Trace ID 下的全部片段去重，节点数和错误状态取实际 Span，包含筛选时间窗外的子节点。只有候选片段达到上限且有效根节点不超过 limit 时才回退到完整范围求页。完整查询不物化整张 Span 表。同一时间戳按 Trace ID 降序翻页。指标查询按固定字段逐快照编码。普通字符串引用当前行的文本，带转义的字符串由解码器还原。标签和 OTLP 元数据继续支持嵌套 JSON，响应沿用原来的字段顺序、空值和截断语义。

Rust 对链路列表和指标快照分别合并同一租户排队中的相同请求。先鉴权、校验参数并申请查询席位，再按解码后的完整参数键值匹配，参数顺序不影响匹配。连接就绪后在执行查询前移除该组，之后到达的请求独立读库。每个请求单独返回和审计，共享一次 SQL 查询流程和一份编码结果。首个客户端离开不影响其他等待者。开始执行前所有客户端都已离开时跳过查询，执行失败时仍在等待的请求收到可重试的 503。各租户没有跨请求的结果缓存。按租户和接口分别统计每组从请求准入前到执行的等待、读取并构造结果、最终编码耗时。每阶段只保留计数、累计和峰值等固定大小的统计，不保留查询参数和响应内容。

两类接口共用每租户 4 个大响应发送席位，响应达到 1 MiB 时申请。等待期间保留查询准入配额，数据库连接在生成结果后归还。每份响应由 HTTP 层释放最后一片数据后收回席位。等待发送席位超过 5 秒返回 503。该限制不约束单个结果的大小、系统网络缓存或进程 RSS。详见[大数据量查询压测](production-ingest.md#大数据量查询压测)。

保留 `GET /api/traces` 和 `GET /api/traces/{traceId}`，新增参数均为可选参数，旧的 `limit` 调用仍返回 `traces` 数组。

列表参数：

| 参数 | 含义 |
|---|---|
| `service` | 按展示根服务精确筛选 |
| `participantService`、`participantInstance` | 按任一 span 的服务/实例归属筛选，用于指标和进程联动；`participantInstance` 必须与 `participantService` 同用 |
| `error` | `true` 只看错误，`false` 只看成功，缺省不过滤 |
| `minDurationMs`、`maxDurationMs` | 按根 span 耗时筛选，边界含等于 |
| `fromMicros`、`toMicros` | 按根 span 开始时间筛选，使用 epoch 微秒 |
| `traceId` | 精确查找 traceId |
| `q` | 匹配根名称或完整 traceId；第一版不扫描所有 span 文本 |
| `limit` | 默认 50，最大 500 |
| `cursor` | 上一页返回的不透明游标，不能与页码混用 |

列表一行代表一个逻辑 `traceId`，不是把每个服务上报的 trace 对象分别显示。存储层先按 `traceId` 聚合再分页，浏览器不能只在当前页去重，否则跨服务摘要会造成重复行和错误页大小。

- 候选根取各上报对象的 `rootSpanId`；优先选择 `parentId` 为空的候选，再按 `(startMicros, service, instance, rootSpanId)` 确定唯一的展示根。没有无父候选时取最早候选，并在详情中保留“外部父节点缺失”提示。
- 列表的 `service`、`instance`、`rootName`、`rootSpanId`、`startMicros`、`durationMicros` 来自展示根；`minDurationMs`、`maxDurationMs` 和根名称关键字也针对展示根。
- `serviceCount` 按不同服务名计数，`spanCount` 统计该 traceId 下全部已存储且去重的 span，`error` 为任一所存 span 出错；不能只用展示根所在服务的摘要代替全链状态。
- 列表固定按 `(startMicros DESC, traceId DESC)` 排序，游标包含这两个值，避免自动刷新插入新数据后下一页重复或漏项。
- 响应保留 `traces` 数组并增加 `nextCursor`、`hasMore`，不为了显示总页数额外执行全量 `COUNT(*)`。

详情响应保留 `traceId`、`spans`，并增加：

- `services`：本链涉及的服务、实例和已知语言；无法从进程注册信息确认语言时显示“未知”，不能默认当作 Java。
- `roots`：各上报对象的根 span，用于识别多根和跨服务入口。
- `startMicros`、`durationMicros`：按所有 span 的最早开始和最晚结束计算，而不是只取某一个服务的根时长。
- `error`：任一 span 出错即为 true。
- 每个 span 增加 `service`、`instance`，页面不再把整条链错误地归到第一个上报服务。

未知 traceId 返回 404，非法参数返回 400，存储暂不可用返回 503；响应不泄露 SQL、文件路径或服务器堆栈。现有 `/api/metrics`、`/api/processes` 的响应外壳保持不变。

### 11.7 链路页面

控制台与 Rust 登录页提供简体中文及英语。界面语言依次采用 URL 的 `lang`、浏览器保存的选择、浏览器首选语言（英语使用 en，其余默认简体中文）。语言选择保留当前路由与查询条件；翻译限于界面文案，采集的服务名、日志和异常栈沿用原文。

页面以“链路”为主视图，指标和进程作为独立页签，不再把三个长 section 全部堆在首屏。

**筛选区与列表：**

- 时间范围：最近 15 分钟、1 小时、24 小时和自定义起止时间。
- 服务、成功/失败、最小/最大耗时、根名称或 traceId 关键字。
- 查询、重置、自动刷新开关；查询条件同步到 URL，刷新或分享后仍能恢复。
- 表格显示时间、完整根名称、服务、展示根耗时、服务数、span 数、错误状态和缩短 traceId；耗时 tooltip 注明它可能与详情的全链时间跨度不同，点击缩短 ID 可复制完整值。
- 服务端分页提供“上一页/下一页”和页大小，不再每次只取固定 200 条后做本地过滤。
- 自动刷新只更新第一页摘要；用户查看历史页或详情时不抢滚动位置、不清空当前选择。

**详情布局：顶部摘要 + 左侧 Call Tree + 右侧节点工作区：**

- 顶部是完整链路摘要条：错误/正常状态、展示根名称、开始时间、全链耗时、完整 traceId 和复制按钮、HTTP 响应码、入口服务；第二行展示服务数、span 数和错误数。响应码取展示根标签，缺失或为 0 时显示“未知”，不能默认写成 200。
- 摘要下提供 `Call Tree` 和 `Call Map` 页签。Call Tree 是默认视图；Call Map 使用同一批 span 生成有向服务/实例调用图，HTTP EXIT 指向下游 ENTRY，不能放空壳页签或另造调用关系。
- 左侧 Call Tree 占详情宽度约 34%，桌面端最小 360 px、最大 480 px。按原始 `parentId` 建树并深度优先展示，节点显示组件图标、名称、服务、实例和耗时；支持折叠、名称/URL/SQL/标签搜索、耗时过滤、只看错误和下一个错误。
- 行键使用 `service + instance + spanId`。找不到父节点的 span 作为森林根，`parentId` 非空的孤儿节点标注父数据缺失；spanId 冲突、多个父候选或环保留全部节点并提示，不覆盖节点、不猜测父子关系。
- 右侧是与左树联动的节点工作区，不再是列表后追加的平铺详情。点击任一节点后显示节点名称、服务/实例和组件，并提供“详情 / 耗时 / 错误”可用页签；当前没有代码栈和日志数据，不展示“代码栈”“日志”空页签。
- “耗时”页提供列表/瀑布图切换、自适应全链、放大、缩小和全屏。时间轴取所有 span 的最早开始和最晚结束，节点行显示层级、服务/语言、ENTRY/EXIT、相对开始时间、耗时和比例条。
- 左树选中节点与右侧瀑布行保持同步；跨服务 EXIT 与下游 ENTRY 有明确关联，选中任一端时同步高亮另一端。错误节点使用统一红色标记并自动展开到对应位置。
- “详情”页显示 HTTP（`http.method`、`http.url`、`http.status_code`）、JDBC（SQL 结构、`db.type`、`db.system`、`db.rows` 和可用的指纹）、`error` 和服务实例；原始 JSON 默认折叠。“错误”页只展示已上报的 error 文本，未采集堆栈时明确说明，不伪造代码栈。
- 负偏移、异常耗时和数据质量问题显式提示，不通过取绝对值或钳为零掩盖。动态文本使用 `textContent` 或安全 DOM API。
- 加载、空结果、查询失败、trace 不存在和存储不可用均有明确状态；请求失败不覆盖已显示的成功数据。
- 详情 URL 使用 `#trace=<id>` 并记录视图、选中节点、过滤条件和缩放状态，支持浏览器前进/后退、复制分享和返回原列表位置。

#### 11.7.1 视觉方向

目标不是把现有表格换一层颜色，而是做成**现代、克制、信息层级清楚的可观测性控制台**。第一版采用“深靛灰导航侧栏 + 雾白工作区 + 白色内容卡片”，以蓝紫作为品牌主色、青色辅助跨服务信息、绿色表示成功、珊瑚红表示错误。避免大面积渐变、强烈发光、过度阴影和无意义动画。

- 链路分析是视觉中心，装饰不能挤占瀑布图空间。
- 服务名、方法、URL、SQL 和耗时是主要信息，ID、实例和技术标签是次要信息，通过字号、字重和颜色区分。
- 第一版不做明暗主题切换，先把一套主题做到完整一致；所有图标使用内联 SVG，不依赖图标字体或外部图片。
- 中文使用系统无衬线字体，数字和 ID 使用等宽字体与 tabular numbers，保证耗时列和瀑布图刻度对齐。

#### 11.7.2 页面结构与线框

桌面端使用 232 px 固定侧栏、64 px 顶栏和自适应内容区；内容区内边距为 24 px，卡片间距为 16–20 px。宽屏不设置过窄的 `max-width`，优先让链路名称和瀑布图可读。

**链路列表：**

```text
┌────────────────┬──────────────────────────────────────────────────────────────┐
│ mini·APM       │ 调用链                                      最近 1 小时  刷新 │
│                │ 跨服务请求分析与故障定位                                      │
│  ● 调用链      ├──────────────────────────────────────────────────────────────┤
│  ○ 指标        │ [时间] [服务] [状态] [最小耗时] [关键字……]   [重置] [查询]   │
│  ○ 进程        ├──────────────────────────────────────────────────────────────┤
│                │  时间 / 根名称 / 服务 / 耗时 / 服务数 / Span / 状态            │
│  本地环境      │  10:21:36  GET /api/node    node-demo   135 ms   3    8   正常 │
│  ● 已连接      │  10:21:34  GET /api/orders  order       822 ms   2    5   错误 │
│                │                                                  < 上一页 下一页 > │
└────────────────┴──────────────────────────────────────────────────────────────┘
```

**链路详情：**

```text
[错误] GET /api/node                                      [复制链接] [返回列表]
开始 18:42:40.811 · 全链 18.8 ms · traceId 6f8c89a0… · HTTP 200 · node-demo
3 个服务 · 8 个 Span · 0 个错误
[Call Tree] [Call Map]
┌──────────────────────────────┬───────────────────────────────────────────────┐
│ [名称/URL/SQL 搜索] [耗时筛选]│ GET /api/orders/1 · demo-order                │
│ ▾ GET /api/node              │ [详情] [耗时]                    [全屏] [关闭] │
│   node-demo · 18.8 ms        │ [列表 | 瀑布图] [适应全链] [−] [+]            │
│   └ EXIT GET /orders         │ 方法              偏移       时间轴            │
│     └ ENTRY GET /orders      │ GET /api/node     0 ms    ███████████████     │
│       demo-order · 6.6 ms    │ └ EXIT /orders    0.3 ms    ██████████████    │
│       ├ JDBC SELECT …        │   └ ENTRY /orders 5.3 ms      ██████          │
│       └ EXIT /stock          │     └ JDBC        6.3 ms      █               │
│         └ ENTRY /stock       │                                                │
└──────────────────────────────┴───────────────────────────────────────────────┘
```

详情是独立视图，不把链路列表永久挤在半屏。桌面端左树和右侧节点工作区同屏联动；选中节点、切换 Call Map、错误定位或复制链接后，URL 和滚动位置可恢复。

#### 11.7.3 设计令牌

实施时先定义 CSS 变量，组件不各自发明相近颜色和尺寸。

| 令牌 | 值 | 用途 |
|---|---|---|
| `--color-bg` | `#F5F7FB` | 工作区背景 |
| `--color-surface` | `#FFFFFF` | 卡片、表格、检查器 |
| `--color-surface-subtle` | `#F8FAFC` | 表头、筛选区、次级背景 |
| `--color-sidebar` | `#171D2D` | 导航侧栏 |
| `--color-text` | `#182230` | 主文本 |
| `--color-muted` | `#667085` | 次要文本 |
| `--color-border` | `#E4E9F0` | 分隔线和卡片边框 |
| `--color-primary` | `#4F46E5` | 主按钮、选中态、焦点 |
| `--color-primary-hover` | `#4338CA` | 主色 hover |
| `--color-accent` | `#0891B2` | 跨服务与信息提示 |
| `--color-success` | `#087A5B` | 正常状态 |
| `--color-warning` | `#A15C00` | 慢请求与数据质量提示 |
| `--color-error` | `#D92D20` | 错误状态 |

- 字体：`"Segoe UI", "PingFang SC", "Microsoft YaHei", system-ui, sans-serif`；代码与数字使用 `ui-monospace, "Cascadia Code", Consolas, monospace`。
- 字号：页面标题 28/36 px、区块标题 18/28 px、正文 14/22 px、辅助文字 12/18 px；traceId 不用大号标题抢占空间。
- 间距采用 4、8、12、16、20、24、32 px 阶梯。卡片圆角 12 px，输入和按钮圆角 8 px，状态徽标使用全圆角。
- 阴影只用于浮层和检查器：常规卡片以 1 px 边框为主；浮层阴影不超过 `0 12px 32px rgb(16 24 40 / 14%)`。
- 控件高度统一为 36 px，主列表行高 52 px，瀑布图行高 40 px；可点击区域至少 40×40 px。

#### 11.7.4 关键组件表现

- **导航**：品牌标识简洁，当前页使用浅色透明底和左侧高亮条；折叠后仍保留可访问名称和 tooltip。底部显示本地环境、收集端和存储连接状态，不用装饰性账户头像。
- **筛选卡片**：标签放在控件上方，placeholder 只给示例；常用条件一行排列，次要条件可展开。主查询按钮保持唯一，重置使用次按钮。
- **状态徽标**：浅色底 + 深色文字 + 小圆点，正常/错误同时有文字，不能只靠红绿区分。
- **链路表格**：根名称优先显示并支持单行省略和完整 tooltip；耗时右对齐，ID 等宽；hover 有浅底色，选中行有 3 px 主色边条，整行可点击且有键盘焦点。
- **链路摘要条**：状态、根名称、开始时间、全链耗时、traceId、HTTP 响应码和入口服务一目了然，服务数/span 数/错误数作为次级信息，不使用抢占空间的大数字卡片。
- **Call Tree**：左侧树表头和搜索区吸顶，选中行有明确边框和浅色底；组件用内联 SVG 图标区分，服务名、实例和错误状态始终有文字，不能只靠图标或颜色。
- **Call Map**：服务节点按真实调用方向连接，显示服务/实例、错误和调用次数；点击边或节点与 Call Tree 选中项同步，缺少位置数据时使用稳定的层次布局，不随机跳动。
- **瀑布图**：表头和时间刻度吸顶；层级辅助线淡而清楚；条块圆角适中，hover 同步高亮跨服务 EXIT/ENTRY 对；提供适应全链、放大、缩小和重置。服务色只辅助识别，行内始终显示服务名。
- **节点工作区**：基本信息使用两列定义列表，长 URL/SQL 自动换行；复制操作靠近字段，原始 JSON 默认折叠并展示接口返回的 Span。错误详情置于顶部但不自动弹出遮挡页面的对话框。
- **请求日志**：Rust Collector 接收从 Tomcat 访问日志提取的时间、方法、路径、状态码和两个关联 ID。按 `(trace_id, span_id)` 精确查询当前 HTTP 入口 Span，在节点区与异常堆栈一起展示。日志可以早于 Span 入库。页面支持延迟到达后的手动刷新。
- **应用 ERROR 日志**：HTTP 入口节点另显示应用实际写出的 ERROR 时间、logger 和消息。以上报的 Trace ID 和 Span ID 精确匹配。请求日志、应用 ERROR 和探针异常堆栈有独立标题，便于比较来源。
- **反馈状态**：加载使用与最终布局一致的骨架屏；空结果使用简洁内联 SVG 和清除筛选操作；成功提示用短暂 toast，查询失败使用可重试的持久提示。
- **图表**：指标图使用统一坐标、网格和 tooltip，不引入样式不一致的第三方默认皮肤。

#### 11.7.5 响应式、动效与可访问性

- 小于 1200 px 时左树缩至 320 px，节点工作区可改为底部抽屉；小于 768 px 时 Call Tree 占满宽度，选中节点以最高 70vh 底部抽屉展示详情/瀑布，侧栏折叠为顶部导航，筛选项换行。
- 小屏表格可切换为链路卡片，不允许整个页面横向滚动；只有瀑布图内容区可以独立横向滚动。
- hover、选中、抽屉和 toast 使用 120–160 ms 过渡，不改变布局尺寸；遵守 `prefers-reduced-motion`，关闭非必要动画。
- 正文和控件对比度至少 4.5:1，焦点轮廓清晰；键盘可完成查询、翻页、打开链路、切换 span 和关闭检查器。
- 图标按钮有 `aria-label`，状态同时提供文字，加载状态使用 `aria-live`；不能只依赖颜色、hover 或动画传达信息。

#### 11.7.6 链路定位操作

- 详情工具栏提供服务、ENTRY/EXIT、只看错误和名称关键字过滤；这些条件只过滤已加载的详情，不改变服务端列表查询语义，并显示“当前可见 / 总 span 数”。
- 提供展开全部、折叠到根、上一个/下一个错误；定位错误时滚动到对应行并移动键盘焦点，不能只闪一下颜色。
- 多根链路在摘要下列出根节点，点击可定位；返回列表时恢复原筛选、游标和滚动位置，分享链接恢复 trace、选中 span 和详情过滤状态。
- Call Tree 与 Call Map 共享选中服务/实例和过滤条件，切换视图不重新请求 trace、不丢失展开状态；键盘可切换节点、视图和右侧页签。
- RED（请求率/错误率/耗时）统计、关键路径、Trace 对比、通用应用日志和 Profiling 联动属于后续迭代。

#### 11.7.7 慢 SQL 指纹与调用明细

- Java 在 JDBC 入口仅读取已知驱动的语句模板或 Statement 入参，不调用驱动的调试字符串，不上报连接 URL。缺少模板时使用 JDBC。Rust 在进入写队列前归一化原协议 JDBC 和受支持的 OTLP SQL 节点。新名称仅含结构关键词、标点和占位符。数据库类型与规范化的词法序列生成 SHA-256 摘要，普通标识符参与摘要，字面值与绑定占位符统一为 `?`。SQL 节点移除可能复述语句的错误文本，保留 Span 错误状态。写队列按解压原文和规范化 JSON 中较大的字节数计费，使用流式计数避免再复制报文。
- 复用租户的 spans 表。Rust `GET /api/overview` 的 `slowSql` 按服务、数据库类型和 `mini.sql.fingerprint` 汇总 JDBC 及具有指纹的 OTLP 数据库 EXIT，按连续分位数 P95 降序取前 12。耗时相同时按开始时间、Trace ID、实例和 Span ID 降序确定最慢样本。旧 JDBC 按原名称的独立摘要聚合，读详情时隐藏原名与旧标签，不修改历史库。拓扑按调用服务与引擎归类，无法确定引擎时使用 jdbc。
- `GET /api/sql/calls?service=…&fingerprint=…` 需要查询权限。可传毫秒 `fromMs`、`toMs`、整数 `minMs`、布尔 `errors`、`limit`（默认 25，最大 100）和 `cursor`。先按窗口、服务、耗时和标签预筛，再精确比较摘要。基于与最慢样本一致的五字段排序向下翻页，返回 `calls`、`hasMore`、`nextCursor`。跳转以 Trace ID 定位链路，再用服务、实例和 Span ID 选中节点。切换链路时先清空旧内容，避免请求异常时仍显示上条数据。[部署与限制](production-ingest.md#慢-sql-与链路定位)

#### 11.7.8 SQL 调用与数据库指标

- 每次调用可以关联一个目标。同一服务与指纹跨多个库时依旧共享排名，调用列表各行与 Span 详情独立读取目标。无目标时不按应用实例、数据库类型或 SQL 文本猜测。
- Java 探针加载配置时构建 `jdbc.target.<别名>` 映射，默认关闭目标读取。启用后仅对 MySQL 和 PostgreSQL 调用驱动本地访问器，按去除查询串的单主机 JDBC 地址精确匹配。重复目标、无法识别的地址与不支持的驱动不附加标签。探针不持有连接，也不导出连接地址。MySQL Connector/J 的预编译模板从内部 query 的 originalSql 读取。
- Rust 对 JDBC 与 OTLP 数据库客户端的 `mini_apm.db.instance` 只接受 PostgreSQL 和 MySQL 的 1–128 位实例别名，格式为 `[A-Za-z0-9][A-Za-z0-9_.-]{0,127}`。复用原 Span 标签，调用接口增加可空 `dbInstance`，不新增表或后台任务。实例别名由上报方负责，必须与同租户的采集实例一一对应。
- 点击「数据库指标」才打开原指标页，固定 `infra.postgresql` 或 `infra.mysql`、目标别名、Span 起止各外扩 5 分钟。空窗口不切换到其他实例，失败可重试。浏览器后退恢复展开的调用列表和筛选。

#### 11.7.9 从数据库指标反查 SQL

- Rust 的 PostgreSQL 与 MySQL 指标页提供「关联 SQL」。手动展开才发起查询，使用最近一次成功查询的实例和时间窗并暂停自动刷新。收起或重新查询指标会清除结果。支持按应用服务全名过滤、指纹与调用分别翻页、查看最慢样本、按错误与最短耗时找单次调用。浏览器后退保留筛选与页码。
- `GET /api/sql/groups` 要求查询权限、`dbSystem`（postgresql 或 mysql）和 `dbInstance`（合法实例别名）。使用当前租户只读连接，可选 `service`、`fromMs`、`toMs`、`limit`（默认 12，上限 50）和 `cursor`。先按带引号的别名预筛，再一次解析数据库类型、指纹和实例别名。只统计有指纹且精确匹配的 JDBC 或 OTLP 数据库 EXIT。返回 `slowSql`、时间窗、目标、`hasMore`、`nextCursor`。以未舍入 P95 和次数降序、服务与指纹升序作为分页键。
- `GET /api/sql/calls` 可成对指定同样的 `dbSystem` 与 `dbInstance`，仅传一个或值无效返回 400。排名和明细使用同一范围。无目标时保留旧总览跨库统计。固定时间窗不冻结底层数据，迟到的 Span 可能更改排名。
- 这两个只读请求收到 503 且 `Retry-After` 为 1–5 秒时，前端等待指定时间并加入 0–250 ms 随机延迟，最多自动重试一次。面板被关闭或查询被替换时不重试。仍失败时由用户选择是否重试。没有新存储或常驻缓存。

#### 11.7.10 日志中心与调用节点互查

Rust Collector 在根 HTML 上声明 `data-log-search`，启用中英文独立页面 `#logs`。共用同一 HTML 的 Java Collector 隐藏入口。筛选区优先显示时间、类型和正文或路径，服务、实例、状态、Logger 与两种 ID 放入可展开区域。移动端将时间、正文和操作纵向排列。匹配片段使用文本节点高亮，提供复制 ID、加载、空结果、清除筛选及重试操作。

- 独立的只读 `POST /api/logs/search` 走原租户查询权限和审计，正文留在 JSON 中。查询请求日志、旧应用 ERROR 与新的 application_logs 三种来源，每个入口只写所属表。默认最近一小时，单次上限 24 小时，每页 1–100 条。SQL 绑定参数，按时间、Trace ID、Span ID、来源及来源剩余主键倒序，用游标翻页。固定筛选窗口，迟到数据仍可能改变结果。旧库的 ERROR 正文和 Logger 返回前再次脱敏并核对匹配，跳过仅在隐藏内容中命中的行。
- 先取每类候选，再只对候选的 Trace ID 和 Span ID 解析服务与实例。同一租户且节点唯一时生成包含服务、实例与 Span ID 的详情链接。缺失或重复的节点保留日志并提示，旧记录按服务或实例筛选时排除。新应用日志直接按上报的服务、实例和级别过滤。没有链路时保留来源信息，隐藏跳转，只为唯一匹配的 Span 使用其真实服务和实例构造详情链接。错误跳至错误页签，返回时在当前页面会话中保留原结果与焦点。节点反查按两个 ID 和节点前后各五分钟查两类日志，总窗口截到 24 小时。
- 每个租户在共享读池之前为日志搜索设置独立等待队列。执行上限取读连接数减一（至少一个）与租户工作名额一半向上取整的较小值。有两条及以上读连接时为链路等普通查询留出容量。至多再等待 32 个请求，最长 6 秒。共用读写保护原有的 100 ms 等待策略不变。搜索总期限 12 秒，超时尝试中断对应查询。查询与写入复用既有预算，监控项见[日志中心](production-ingest.md#日志中心)。

#### 11.7.11 应用日志检索和分层存储

- 内嵌库沿用单写入队列，`application_logs` 按 `event_id` 幂等，批内按时间排序。应用侧走独立文件采集进程或 OTLP。文件读取有行长、批大小、确认和游标约束。新接口允许 Trace ID 和 Span ID 同时为空。用于数据库排序的空 ID 用空字符串表示。请求路径记录及旧 ERROR 接口仍按原协议处理。
- 热数据保留在 DuckDB。按时间倒序，先查窗口末尾 60 秒，结果不足再查询前面的不重叠区间。分页保留原起止时间和主键排序。每租户最多记录 128 个空结果区间，保留 SHA-256 筛选指纹、时间和并发状态。游标与上下文查询不复用空结果。服务和实例筛选仅在开启应用日志首页缓存时参与复用。日志写入确认前作废时间重叠的记录和进行中的扫描。Quack 跳过这些优化。
- 可选 `MINI_LOG_HINT_HOURS` 在进程启动时，以最新一条应用日志的 UTC 小时为末桶，对近期历史正文流式构建每小时 128 KiB 的位图。对 DuckDB 小写化后的连续三字节片段做哈希。只跳过确定不命中的历史前缀，位冲突继续走精确 SQL。少于三字节或包含 ASCII 和支持的汉字以外字符的关键词走普通查询。提交后的新数据增量更新位图，见 11.7.15。摘要不持久化，未配置时关闭。
- 冷数据由离线命令从已关闭的单租户库按 UTC 小时导出 ZSTD Parquet。逐分区回读核对行数，最后发布清单。离线检索仅打开匹配小时，使用与热库相同的应用日志过滤与游标规则。归档不含 Span，用原始 ID 回查仍在保留期内的链路。操作不自动删除热库记录，归档目录由运维按租户隔离和保管。

#### 11.7.12 普通文本、在线冷热联查和应用日志上下文

- 应用日志文件采集默认仍为 JSON Lines。文本模式以换行符、堆栈续行规则或行首时间戳分组。批次最多 32 个事件，单事件最多读取并保留 128 KiB，超限后继续分段读到事件末尾并跳过。跟随文件时，未封口的记录留在游标之后，最后一个完整的多行事件等待约 1 秒静默。重试保留同一批次的时间、边界和 ID。文本 ID 以偏移量开头，哈希覆盖服务、实例、文件设备及 inode、偏移与原始内容。
- 内嵌库可在启动时按已认证租户挂载一份只读快照。目录从 `MINI_LOG_ARCHIVE_ROOT/<tenant>` 推导，文件从清单中的 UTC 小时整数推导。清单、租户目录或分区为符号链接时拒绝加载，Unix 还检查分区硬链接数。未提供根目录或缺少该租户目录时只查热库。已挂载文件保持不可变，按周期读取新清单。归档路径不进入 API。可选小时摘要在同一预算内覆盖两端。
- 对每段查询仅打开时间重叠的 Parquet 文件。应用日志冷热分支各取有序的 limit+1 条，按不可变事件 ID 去重，重叠时取热库副本。再与旧 ERROR 和请求日志合并，按既有游标排序。旧 ERROR、请求日志和链路不从归档恢复。热数据过期不影响冷文件可查性，只读模式下冷文件的保留和销毁由运维另行管理。
- `POST /api/logs/context` 复用搜索的租户、权限、审计、超时及读池限制。用事件类型、毫秒和 ID 定位锚点，后端从记录确定服务与实例。在前后各 5 分钟内按完整排序键双向取邻居，返回时间正序，默认每侧 10 条，上限各 50。关键词、级别与 Trace ID 不限制邻居。内嵌库用同一读事务，只有旧 ERROR 需要查 Span 确认归属。页面弹窗突出当前行，可展开、重试、按 Esc 返回原筛选及页码。上报和查询示例见[接入说明](production-ingest.md#日志中心)。

#### 11.7.13 自动冷热分层、分区刷新与中文子串

- 内嵌收集端可选自动管理每租户的 `application_logs`，以 UTC 整点减热窗口小时数为边界，每轮最多处理最早一个已关闭的热库小时。独立连接复用该租户的 DuckDB 内存和线程配额，全进程串行维护。总保留周期默认无限，显式开启后，过期冷分区从清单退出，过期热行按小时清除。托管期间通用清理跳过此表。配置见[运维说明](production-ingest.md#自动冷热分层与保留周期)。
- 首次托管时在事务内复制并核对表，保留列序、类型和非空约束，去掉容易在批量删除时耗尽内存的字符串主键索引。单写线程内批去重，启动时流式构建每租户 16 MiB 的 Bloom 过滤器。可能命中的批次仍查完整事件 ID，回滚和已归档 ID 留下的位只会增加复查。关闭托管后仍识别该表布局。事件 ID 的内容与时间必须不可变。
- 在同一事务快照中导出整小时、确定清理范围并暂存首段删除。大分区在持续写入时可按 11.7.17 分段清理热表。迟到数据与同小时旧分区按 ID 合并。写入新文件、同步、核对列和小时行数，原子替换清单，等待当前日志查询释放读锁，切换内存快照后才提交热库删除。中断可能留下重复副本，由查询及后续合并去重。仅在提交后回收退出清单的托管文件。崩溃残留的未引用文件留待核实，禁止按通配符清理。
- 只读模式轮询外部清单。新文件验证失败保留旧快照。发布时清空日志查询缓存，外部变更还停用旧摘要。中文相邻汉字对和 UTF-8 连续三字节共用原位图，纯汉字及数字组合可直接按原文匹配。正文仍以精确子串命中为准，默认按连续文本搜索。

#### 11.7.14 归档让行、链路优先与日志存储视图

- 同租户的内嵌读池至少有两个连接时，链路列表、详情、节点请求日志、异常和 Pod 关联使用单独的有界准入队列。其他读操作在取得连接前先取得普通读席位，席位数为连接数减一，并持有到阻塞查询结束。链路可使用所有空闲读连接。单连接与 Quack 延续共享方式。未隔离操作系统 CPU、磁盘和 DuckDB 实例内存。
- 内嵌模式的 `GET /api/traces/{id}` 通过鉴权和读准入后，按当前租户和原始 32 位十六进制 ID 复用最近 10 秒内访问过的详情响应。命中时更新最近访问时间，只缓存成功响应，每条最多 64 KiB，优先淘汰最久未访问的条目，最多 256 条，响应正文预算由 `MINI_TRACE_CACHE_KIB` 控制。过期按读取时判定，空闲时不启动清扫线程。命中不占 DuckDB 连接，仍逐请求审计。Quack、列表和节点日志等独立接口不走这一缓存。
- 新的原生或 OTLP Span 批次在回执前按 Trace ID 失效。进程登记和 OTLP 指标可能改变服务语言，清空该租户缓存。普通写队列中的管理事务也清空缓存，包含保留清理。查询开始时取得版本号，若期间发生上述失效则放弃回填，防止旧快照覆盖新数据。无关 Trace ID 的新写入保留其他已缓存详情。缓存依赖嵌入式收集端独占数据库写入。
- 自动归档把大小时切为最多 12 个等时长 Parquet 分片，清单仍以完整小时为发布单位。清单中的 `slices` 依序保存各文件长度，读文件时由 UTC 小时、随机版本和序号生成路径，校验分片并裁剪时间范围。按每 85000 行规划一片，按等时长分片，因此不能保证各片行数相等。分片之间、热删除之前检查查询、审计和写队列压力。查询排队时按上一片实际耗时让出一至三个周期，删除前使用最慢片耗时。最近 120 ms 内审计执行超过或等于 20 ms 也触发短暂让行。单条 COPY、删除和提交不会在中途暂停。
- 预热期间用精确的相邻汉字对作为键，每个键指向一组分钟位图，每小时一个 64 位字。只增加词项，不驱逐已跟踪词项，上限 8192。交集缩小应用日志候选窗口，保留未覆盖的首尾和迟到写入区间。过多离散窗口退回普通扫描。所有候选在 DuckDB 中用参数绑定筛选并在脱敏后复核。多词模式按空格拆分，最多八个词，全部命中才返回。默认模式保持连续文本语义。
- 「系统与存储」内显示热库已持久化块估算、冷文件实际字节、两侧行数、压缩抽样、策略、链路席位和当前小时分片进度。刷新阶段状态使用轻量接口，切换后重新取完整统计，隐藏页面停止请求。读压缩元数据时锁定快照，仅访问最多 12 个文件的页脚，每份快照缓存结果。缺测显示占位，失败可重试。详见[服务端配置和统计口径](production-ingest.md#归档限速和存储视图)。

#### 11.7.15 日志搜索、中文分词与增量索引

- 日志页先取有序候选，再用不重复的非空 Trace ID 缩小 Span 范围。内嵌读连接把动态过滤阈值设为 128，涵盖最大页及探测下一页的 101 条记录。最终按两种 ID 关联，在库中有多个候选时保留歧义状态。查询计划仍由 DuckDB 决定。
- 可选的中文分词使用内置运维及交易词表，在连续汉字内按最长词匹配。保留未知片段和非汉字标识符。分词全部命中、手动全部词和任一词都保留正文复核。多级别取并集，服务、实例、Logger、两种 ID 取交集。排除短语对应用日志在脱敏后判断，避免旧库的未脱敏字段影响排除结果。高排除率会增加候选翻页。
- 启动流式构建摘要和分钟倒排。已提交的应用日志经单写入线程在确认前更新对应 UTC 分钟。向前跨小时轮转位图并清空过期槽位，窗口内迟到写入补位，重复位幂等，旧于窗口的数据直接查询。所有词匹配取分钟交集，任一词匹配取各词候选并集，某个可选词无覆盖则放弃分钟剪枝。位图只用于排除，删除留下的位只能增加复查。外部清单更新后暂停索引直到重新预热。
- 单租户内嵌库最多复用 64 个脱敏应用日志首页，默认预算 4 MiB，10 秒内有效。筛选指纹包含匹配方式和排除条件。缓存区间须包含本次时间窗，且裁剪后仍有下一条或已完整读取，重新生成游标。日志写入使可能受影响的结果和在途填充失效，链路按依赖失效，管理操作和外部导入清空缓存。本地分区发布和每次删除提交时丢弃空结果与在途填充，保留查询起点在受影响小时之后的页面。对范围更宽的截断页，仅当含预取的最后一行仍在该小时之后时保留。其余页面重新读取以更新归档标志。跳过 Quack、上下文和带游标请求。配置及复测见[日志中心](production-ingest.md#日志中心)。

#### 11.7.16 持续写入与大词表

- 每个应用日志首页记录本页含预取的 Trace ID 指纹，使用排序去重的 64 位整数。指纹只用于失效，发生碰撞时会多淘汰，实际匹配仍用完整的双 ID。单写线程在写入确认前移除可能受影响的页面。未完成的查询暂存这期间变更的指纹并在填充前复查，超过 256 次变更就放弃填充。单批超过 256 个链路片段时保守清空。晚到 Span 可以让缺失关联变为匹配，也能使唯一关联变为歧义。
- 旧 ERROR 记录的实例来自 Span。仅靠当前页已显示的 ID 无法发现被服务条件排除的旧记录。因此可能包含此类记录的服务或实例筛选，连同空结果，在任意 Span 写入时失效。内嵌库启动确认旧表为空后可跳过旧表，首次收到旧 ERROR 写入时恢复原路径。新写入日志仍按时间范围失效。
- 内嵌库通过 `idx_spans_trace` 对应的 Trace ID 条件一次取出片段、节点和实例语言。探针写入事务包含根节点，每个片段以服务、实例和 `root_span_id` 识别，按父节点是否为空、开始时间和标识确定入口。跨片段时序、根列表顺序、JDBC 脱敏和时长计算与旧查询保持一致。缺失根节点、未命中和 Quack 回退到摘要表查询。不缓存链路详情，不额外建表。
- 分片之间与热删除前增加对近期慢链路查询的检查，默认单次查询耗时含排队达到 30 ms 后，归档等待最近一次慢查询结束后 120 ms 的恢复窗。原有让行时间计入同一次 240 ms 等待上限。见[分层参数](production-ingest.md#归档限速和存储视图)。
- 8192 个精确双字词项保留到整窗失效。词表满后，后续新词映射到两组各 4096 个分钟位图，取两个槽位的交集。所有位置只置位，轮转时同步清空过期小时。碰撞会增加候选分钟，按原文复核。多词匹配仍使用交集或并集，分散的窗口超过限制时退回扫描。对离散分钟的首尾附加简单时间边界，帮助 DuckDB 跳过不相关的行组。

#### 11.7.17 批量写入与滚动时间窗口

- 写队列以首项入队时刻计算剩余合批时间，排队已超过预算的批次只取当前就绪项。内嵌模式的首项若已含多个遥测项或至少 16 条日志，小预算自动分层时合批等待上限为 5 ms，多分片归档且启用后台检查点时，等待第一个相邻请求的上限放宽到 10 ms，收到后恢复原截止时间。其他内嵌配置为 2 ms，仍受更小的 `MINI_WRITE_FLUSH_MS` 限制。队列、字节上限、提交成功后响应的语义保持不变。
- 自动分层的单写者先在批内按事件 ID 去重，再登记全部 ID。Bloom 过滤器确定整批为新事件时，按毫秒排序并用 DuckDB Appender 直接追加。存在任一可能重复的 ID 就走原有临时表与精确比对，回滚后留下的位只会增加复核。主键表、Quack 沿用原有写入路径。
- 自动分层的内嵌库完成表结构转换后，若启用小时摘要、每租户内存预算至少 192 MB 且至少有两个 DuckDB 线程，复用已有读连接，在临时线程构建正文摘要，同时由写连接加载热表事件 ID 并初始化批写临时表。两者都成功才允许接收请求，失败则中止启动。未满足条件时顺序执行。完整状态中的 `writerWarmup.parallel` 和 `writerWarmup.elapsedMs` 表示实际模式及这部分初始化的墙钟耗时，不含之前的迁移、检查点和之后的业务预热。
- 显式分配给单租户的内嵌 DuckDB 预算在 1 至 384 MB 且开启自动分层时，热表转换后、创建额外连接和加载事件 ID 前执行一次 CHECKPOINT，自动检查点阈值设为 4 MiB，限制并行 vacuum 任务数为 1，将自动检查点跳过 WAL 的阈值设为 64 MiB。归档在每片和删除前检查队列、正在执行的事务及最近耗时至少 30 ms 的写入，沿用有上限的让行机制。
- 大库重启后，首批链路会把大量 ART 索引块读入内存，集中刷盘可能阻塞一次提交数秒。仅在自动分层的单租户内嵌预算为 192 至 384 MB 且数据库文件至少 512 MiB 时，写线程从启动起最多 45 秒、前 128 个成功遥测事务内，只累计含链路且 COMMIT 耗时至少 50 ms 的成功事务的提交时间，排除排队、追加行和缓存失效。累计达到 750 ms，或已尝试过探测且仍有至少 180 ms 的累计耗时、随后连续 4 个链路批次的提交都短于 50 ms 时，若队列为空，清零累计值，尝试获取维护锁并检查 `duckdb_memory()` 的 ART 占用。至少 24 MiB 且队列仍为空时执行普通检查点，探测机会最多 8 次。该数字包含只读索引缓存，仅作启发式判断。动作位于提交成功之后、回执之前，耗时包含在端到端延迟中。探测或检查点失败时停止本次启动的额外尝试，保留已提交的写入结果。两次索引加载之间可能有连续快速提交，故不以快速提交数量判断预热结束。轻量与完整状态在 `writerWarmup.indexCheckpoint` 和 `writerWarmup.indexProbeFailures` 单列耗时与失败数。
- 单租户内嵌预算 192 到 384 MB 且启用自动分层时，复用归档连接和进程内的维护锁。约每秒尝试检查一次 WAL，维护忙则跳过。首次观察到 WAL 回落或准备一次至少 131072 行的归档删除时，将自动检查点阈值从 4 MiB 改为 32 MiB，为持续上报和批量删除留出余量。常规触发线为 WAL 达到 12 MiB，距上次成功的后台检查点结束至少 60 秒。首次后台检查点通常在 WAL 达到 6 MiB 时尝试。已观察到 WAL 回落且近期仍有写入时，首次触发线降到 3 MiB。若上次成功的后台检查点耗时至少 350 ms 且近期仍有写入，常规触发线临时降到 9 MiB，仍遵守 60 秒间隔。近期写入沿用下述 5 秒判断。首次无间隔限制，达到 20 MiB 可跳过间隔。持续写入且 WAL 尚未达到 20 MiB 时，复用归档提交让行，下次写入完成或预算用尽后复核。遥测写线程未执行事务且队列为空时，维护任务才尝试普通 CHECKPOINT。没有强制终止事务或关闭 WAL。写线程不等待维护锁，数据库内部检查点与并发提交仍会相互影响。自动阈值是兜底触发条件，不是文件大小上限。
- 对上述 192 到 384 MB 的后台检查点，若最近 5 秒内采样发现已提交遥测批次计数增加，暂缓合并未填满的行组。执行普通 CHECKPOINT 前把当前租户的 `max_vacuum_tasks` 设为 0，执行返回后无论成功与否都尝试恢复为 1，失败计入 `checkpointFailures`。这个参数作用于整库，维护锁串行化本进程的显式维护操作。连续暂缓次数见 `logTiering.deferredMergeCycles`。有暂缓记录、至少 5 秒没有观察到新批次且 WAL 非空时，即使未到常规触发线或间隔也按常规合并设置尝试一次检查点，成功后计数清零。清零仅表示完成了一次允许合并的检查点。计数保存在内存，空 WAL 不触发。持续写入时可能始终没有合并空档。普通自动检查点和启动检查点仍可合并，写入也可能刚好在后台合并开始后到达并等待。暂缓行组合并可能增加文件碎片和后续整理开销，不改变归档顺序、WAL 持久化和事务成功后的回执时机。
- 内嵌应用日志首页在日志查询准入后，可直接确认精确子串查询无结果。要求启动时已确认旧 ERROR 表为空，未收到旧 ERROR 上报，且在同一分区快照与写入状态锁内，小时摘要能排除从查询起点到请求终点与已知最大时间较小值的整个范围。游标、分词、覆盖不足或锁竞争时仍走原路径。直接排除计入 `pageCache.directEmpty`，开启首页缓存时同时记一次未命中。
- 内嵌链路详情在一次索引查询中读取 Span 和进程语言，按列取值，只解析标签 JSON。Rust 在已加载的 Span 上按开始时间、服务、实例、Span ID 排序，随后沿用根节点选择、缺失片段回退和 SQL 脱敏。Quack 保持原有摘要路径。
- 当上述后台检查点策略启用并分片写入 Parquet 时，若本小时导出期间已提交至少两批遥测，每片复制前及同步前分别等待写入完成且队列排空的机会，每次最多等待 `min(2 × MINI_LOG_YIELD_MS, 120)` 毫秒。等待计入导出总耗时，分别累计为 `copyYieldUs`、`syncYieldUs`，不放大下一片的延迟预算。分片同步、清单文件同步、原子替换和目录同步仍先于热表删除提交。
- 内嵌存储可通过已鉴权的 `GET /api/system/status?blocks=true` 查询当前租户文件和 WAL 字节数，以及 `pragma_database_size()` 的块大小、总块、已用块和空闲块。只返回当前数据库的数字，无路径，不汇总其他租户。走普通读准入，独立于轻量状态轮询，不执行全表计数。文件元数据与数据库统计分别读取，在线采样可能有短暂差异。空闲块代表可复用容量，文件增长还取决于新数据、索引及检查点重写。关库后按列段统计行组与可见行数差额，另看热表整理进度。两种观测都不能推断文件系统的物理碎片率。
- 单租户内嵌预算 1 到 191 MB 且启用自动分层时，计划删除至少 131072 行热日志时，在行数已知、分片导出开始前按每行约 8 字节的行号估算 WAL 增量，加上当时的 WAL 文件大小，向上取整至 MiB，再预留 4 MiB。动态阈值最高 24 MiB。该设置作用于本租户数据库，后续满足条件的删除重新估算。小批次不主动调高阈值。阈值调高后，写线程在发送回执后每 16 个成功遥测事务抽查一次 WAL。若已回落到 2 MiB 以下，尝试获取维护锁并复核，恢复到 4 MiB。维护中或设置失败则留待下一次抽查。重启恢复初始值。目的是减少在归档提交中同时做检查点的机会，仍由 DuckDB 执行自动检查点。该阈值不限制 WAL 文件实际大小，较大的写入、并发写入及引擎内部估算都可能使检查点提前或推迟。需要同时观察后续批次的延迟及磁盘压力。保留单小时事务、清单持久化顺序及提交后回执，不增加常驻线程。
- 在 192 至 384 MB 的托管库中，若已开启归档让行、待转冷的热行达到 524288 条、导出阶段到删除前至少新增两批成功遥测，按导出快照最早到最晚时间戳的范围等分。段数取热行数除以 300000 向上取整，最多 8 段。各段左闭右开，跳过空段，相同时间戳不拆分，行数倾斜时单段可能超过目标。过期清理、小分区、无并发写入等情况沿用单事务。
- 在原始快照内统计各段行数并暂存首段删除。整小时清单持久发布后才能提交首段。后续每段使用独立事务，先核对该段热行数，再在同一快照内删除并校验影响行数。维护锁覆盖全部事务，托管热日志只允许追加，其他清理跳过此表。若行数增加，则保留整段等下一轮重新合并。行数减少视为错误。核对之后才写入的记录不在删除快照中。每次删除提交后清空相关查询缓存，整个过程不依赖跨事务稳定的 rowid。若中途失败，已发布的冷数据与剩余热行按不可变 ID 去重。
- 采用上述动态阈值的大批归档，若维护期间已成功写入至少两个遥测事务，在发布清单并释放发布锁后，每个删除事务优先等下一批写完且队列空闲时再提交。每 2 ms 检查一次，等待预算为 `min(2 × MINI_LOG_YIELD_MS, 120 ms)`，设置为 0 时跳过。这样可减少归档刚开始提交时恰好有前台事务等待的情况。代价是延长归档事务及冷热重叠时间。读路径继续按事件 ID 去重。单纯过期删除不做这次让行。
- `logTiering.lastMove` 保存最近一次已提交热表删除的固定大小统计。导出 `exportUs` 包括分片让行、文件同步和校验，最慢单片 `maxSliceUs` 不含让行。其余字段分别记录删除语句 `deleteUs`、清单发布 `publishUs`、提交前让行 `commitYieldUs`、提交 `commitUs`，单位为微秒。分段删除时删除、提交前让行和提交耗时均累计，`maxCommitUs` 为单次提交峰值，`deleteCommits` 为已提交删除的事务数。`deferredRows` 为本次发现迟到数据后暂缓删除的原快照行数，未计入本轮 `movedRows` 增量。`walBefore` 和 `walAfter` 为删除前和提交后采样的 WAL 字节数，可能包含并发写入，文件不存在或元数据不可读时记 0。`checkpointMib` 为本次设置的触发阈值，0 表示本次没有设置。空轮询保留上次样本。
- 应用日志首页在启动时以热表、旧 ERROR 表最大时间和最晚冷分区末尾建立保守上界。后续用六个时间戳跟踪不同级别，旧错误归入 ERROR。查询右端已覆盖所选级别的上界时，可向后复用页面，仍需满足左端、页长、预取余量、10 秒有效期和 Trace ID 关联要求。每批提交后、回执前，按级别的最早写入时间缩短有效区间或淘汰已有页面和在途查询。延迟到达、相同时间戳和预先写入的未来事件均不得漏查。首次出现旧 ERROR、切换归档、清理数据时保守失效。
- 每个级别保留最多 16 个由连续递增的已提交时间戳证明的空白区间。若排队请求的右端已经落后于最新写入，也能覆盖到下一次已知写入之前。按所有选中级别取最短覆盖。乱序记录清空对应级别的区间，新清单和重新初始化清空全部区间，未知范围回退到请求右端。
- 内嵌应用日志首页仍需通过鉴权、审计和日志查询准入。若缓存覆盖窗口、截取后仍有下一行、首行未被截去且页长一致，复用已脱敏的 JSON 行前缀和游标，按请求重建时间边界和中文分词字段，免去借用数据库连接及重复解析行内容。锁忙、行前缀超过 64 KiB 或需重新裁剪时回退，额外游标纳入缓存预算。计数 `directHits` 是 `hits` 的子集。只有应用日志分支、且索引证明无候选时可以直接返回空页。内嵌链路详情按连接复用参数化语句，依然按 Trace ID 绑定参数，查询结果缓存保持按租户失效。
- 查库时将首个一分钟扫描窗口定位到可能命中的最新时刻。没有旧 ERROR 分支时进一步使用中文分钟索引的最后一个候选区间。返回的 `fromMs` 和 `toMs` 始终采用请求边界。上下文、游标翻页、远程后端不走首页复用。缓存额外记录 `emptyLogRanges.pageCache.rollingHits`，只累计右端超出原始查询的命中。

#### 11.7.18 Rust 收集端容量保护和离线恢复

内嵌库在打开写连接和托管目录后记录设备号和 inode。Linux 和 macOS 每个租户按数据文件和托管冷目录独立采样，取服务账号可用块数乘分配单元大小。阻塞调用在后台执行，两个采样任务互不等待。请求只查看最近一次样本。单次采样结束后等 2 秒再开始，按单调时钟从采样开始计时，满 10 秒仍无新鲜样本、路径无法访问或对象被替换时暂停相应操作。每个门槛默认 512 MiB，设为 0 关闭对应检查。低于门槛后需要额外恢复门槛的 10%（最少 1 MiB），采样失败不会清除低空间状态。

- 数据盘受限时，原生和 OTLP 请求在解码之前及提交到队列之前检查，返回 503 并提示 1 秒后重试。进入队列的任务照常执行。写入线程、WAL、检查点、数据同步和审计保持原有语义。已开始的事务和归档可继续消耗空间。
- 数据盘或托管冷目录受限时，维护任务取得维护锁后跳过本轮托管分层，包括过期清理。只读挂载沿用原逻辑。冷目录单独受限时保留上报能力。就绪接口沿用查询权限和审计，仅检查写线程存活及当前租户的数据盘准入。轻量状态单列容量保护计数，不混入事务失败。
- 停机备份面向本机 POSIX 文件系统。按当前目录规则发现全部租户，对各库取得非阻塞共享记录锁并拒绝遗留 WAL。只复制数据库、托管清单和清单引用的分片。文件逐个计算 SHA-256，回读校验后同步并发布到新目录。恢复必须提供独立保存的清单摘要，重建清单时从受限目录结构和分片字段推导文件名，禁止用摘要清单直接指定输入输出路径。只向新目录恢复。证书、凭据、审计与外部只读归档另行保管。操作步骤见[部署手册](production-ingest.md#离线备份和恢复)。

#### 11.7.19 固定速率写入与查询压测隔离

- 仅在 `--fixed-seconds` 模式将定时上报放入一个独立的 Python 子进程。使用 spawn 启动，传递回环端口、测试 CA 路径和默认租户上报令牌，不继承查询连接。原进程负责并发搜索、链路、AIOps 场景及收集端 RSS 采样。AIOps 自身的造数和规则评估仍由该场景负责。
- 日志和 Span 每路各用四条 HTTPS 连接，先完成 TLS 握手。查询端客户端到齐后，主进程通过管道通知写入端系统单调时钟起点。每批使用固定序号计算计划时间，按计划时间映射到归档窗口和自然经过的每一分钟。唤醒、编码、HTTP 请求和排队时间全部计入最终延迟，积压不能重新起算。两路回执仍须 HTTP 200 且正文为 ok。
- 最新已确认日志的毫秒时间戳放在跨进程共享整数中。更新前取得锁，按最大值合并乱序回执。查询在开始前读取该值，滚动窗口内的最新页仍须覆盖已确认时间点。管道回传写入阶段测量值，逐路检查序号映射的时间偏移完整且无重复。写进程未返回完整结果、超时或异常退出时，整轮失败。
- 单独保存每次归档和全程的线程唤醒延迟、准备耗时和 HTTP 调用耗时分布。各分位数独立计算，不能相加得到总耗时分位数。收集端的 500 MiB 验收范围覆盖启动、预热、混合负载及空闲采样。客户端、辅助探测和收集端分属不同进程，压测端内存不计入该值。

### 11.8 JVM 与多运行时指标展示

页面统一命名为“运行时指标”，Java 实例展示 JVM 布局，Node.js 和 Python 实例只展示各自已采集的能力。默认选择第一个有数据的实例和最近 1 小时；必须先定位到单个 `service + instance`，不能把多个实例的值直接拼成一条曲线。

#### 11.8.1 页面结构与摘要

- 顶部筛选：服务、实例、最近 15 分钟/1 小时/24 小时/自定义起止时间、查询、重置和自动刷新。服务或实例变化后清空不再适用的图表选择，但保留时间范围。
- 实例摘要显示语言/运行时、主机、PID、环境、启动时间、最近数据时间和“查看该实例链路”；不展示系统属性或环境变量。
- Java 的四张摘要卡只放堆内存最新值、进程 CPU 最新值、活跃线程最新值、当前窗口可计算的 GC 次数与累计耗时。Node.js/Python 按第 11.8.2 节已有指标替换或减少卡片；没有足够数据时显示 `--` 和原因，不显示伪造的 0。
- 桌面图表两列排列，顺序为堆内存/非堆内存、GC 活动/进程 CPU、线程/已加载类；移动端改为单列。GC 活动在“次数”和“耗时”之间切换，不用双 Y 轴把不同单位硬放在一起。

```text
运行时指标  [demo-order ▾] [host-a:12345 ▾] [最近 1 小时 ▾] [自动刷新 ●]
Java 17 · host-a · PID 12345 · 启动于 10:00 · 最近数据 3 秒前   [查看该实例链路]
┌──────────────┬──────────────┬──────────────┬──────────────────────┐
│ 堆 42 MiB/1G │ CPU 3.2%     │ 线程 38      │ GC 12 次 / 35 ms     │
└──────────────┴──────────────┴──────────────┴──────────────────────┘
┌───────────────────────────────┬───────────────────────────────┐
│ 堆内存   used/committed/max   │ 非堆内存 used/committed/max   │
│ 实际时间轴 · MiB · tooltip    │ 实际时间轴 · MiB · tooltip    │
├───────────────────────────────┼───────────────────────────────┤
│ GC 活动  [次数 | 耗时] [GC▾]  │ 进程 CPU (%)                  │
├───────────────────────────────┼───────────────────────────────┤
│ 活跃线程；死锁数文字告警      │ 已加载类                      │
└───────────────────────────────┴───────────────────────────────┘
```

#### 11.8.2 真实指标与展示映射

| 展示项 | 当前已有原始指标 | 展示语义 |
|---|---|---|
| Java 堆内存 | `jvm.heap.used`、`jvm.heap.committed`、`jvm.heap.max` | 字节；used 实线、committed 虚线、max 点线，tooltip 同时显示原值和格式化值 |
| Java 非堆内存 | `jvm.nonheap.used`、`jvm.nonheap.committed`、`jvm.nonheap.max` | 字节；max 未上报时省略该系列，不当作 0 |
| Java GC | `jvm.gc.count`、`jvm.gc.time`，均带 `gc` 标签 | 每个 GC 收集器独立序列；由累计值计算相邻差分，次数为整数、耗时为毫秒 |
| Java 线程 | `jvm.threads.live`、`jvm.threads.deadlocked` | live 画折线；deadlocked 作为数值和文字告警，不与线程总数共用另一根 Y 轴 |
| Java 类加载 | `jvm.classes.loaded` | 当前已加载类数的原始 gauge，不计算加载速率 |
| 进程 CPU | `proc.cpu.percent` | 百分比；Java、Node.js、Python 共用名称，但不假设各运行时采集算法相同 |
| Node.js 运行时 | `node.heap.used`、`node.heap.total`、`node.rss`、`proc.cpu.percent` | heapTotal 不能标成 JVM max；内存使用字节，CPU 使用百分比 |
| Python 运行时 | `py.threads`、`proc.cpu.percent`、可选 `py.rss.kb` | Windows 没有 `py.rss.kb` 时隐藏 RSS 卡片；该值来自 `ru_maxrss`，macOS 探针先把字节换算为 KiB，界面统一按 KiB 转为字节并标为“峰值 RSS”，不能冒充实时 RSS |

- 内存按 1024 进制显示 KiB/MiB/GiB，百分比最多一位小数，计数使用整数；坐标轴使用缩写，tooltip 保留完整数值和单位。
- 当前 GC 数据虽以 `type: gauge` 上报，语义实际是累计采样。M9 展示层只对这两个已知指标做差分，其他 gauge 保持原值，不能把所有指标都当计数器。
- CPU 不钳制到 100%；多核运行时可能出现超过 100% 的值，坐标轴按真实数据扩展。
- M9 不新增探针采集项。内存池、直接内存、线程状态细分、GC 暂停直方图、safepoint 和 JFR 事件等列入后续采集设计，不在页面放无数据卡片。

#### 11.8.3 指标查询与序列语义

保留 `GET /api/metrics` 和 `{service, snapshots}` 响应外壳，新增可选 `instance`、`fromMs`、`toMs`；时间使用 epoch 毫秒，起止边界均含等于。旧 `service + limit` 调用仍可用，新版页面始终指定实例和时间范围，避免跨实例串线。

- `limit` 仍表示快照数而非扁平化后的指标点数，旧调用默认 200；页面显式传值，首版最大 20000。按时间范围取最新 N 个快照后按 `timestamp ASC` 返回，若截断旧数据则增加 `truncated: true`，页面必须提示用户缩小范围。
- 24 小时、5 秒间隔约有 17280 个快照，首版不引入服务端降采样。浏览器先在完整原始序列上计算 GC 差分，再按 SVG 像素列做 min/max 抽样，不能只抽点后计算差分，也不能输出上万个 SVG 圆点。
- 横轴使用每个快照的 `timestamp`，不能使用点序号；同一时间窗内各图共享时间刻度和 tooltip 时间。缺测点不补 0，间隔超过该序列最近采样间隔中位数的 3 倍时断线。
- 跟随当前时间刷新时以上次最新 `timestamp` 作为新的 `fromMs`，按 `instance + timestamp + metric_name + labels` 合并去重；边界重复点不能形成第二条序列或额外 GC 差分。
- GC 按 `metric_name + gc 标签` 分组并分别按时间排序。当前值大于等于前值时计算差分；差分为负视为进程重启或计数器重置，该点断开并标记，不能取绝对值、钳为零或继续累加。窗口第一个点没有前值，不参与差分。
- 摘要卡使用原始快照的最新有效值；GC 窗口汇总使用窗口内有效差分之和。不同指标的最新时间可以不同，tooltip 和“最近数据时间”必须能看出来源时间。

#### 11.8.4 图表交互、状态与可访问性

- 每张图有标题、单位、图例、最新值和时间范围；图例可开关系列，hover 或键盘移动显示同一时间的多系列 tooltip。堆内存三条线样式固定，GC 收集器颜色按名称稳定生成。
- 自动刷新只适用于“跟随当前时间”的范围，默认每 5 秒拉取增量并保留图例、时间窗和滚动位置；查看历史范围时暂停自动刷新。切换服务/实例时取消旧请求或用请求序号防止旧响应覆盖新选择。
- 加载使用与图表同尺寸骨架；无数据、仅部分指标缺失、查询失败和存储不可用是不同状态。刷新失败保留上一次成功图表并显示可重试提示，不能清空为 0。
- 显示“最近数据 x 秒前”；数据延迟用警告文字和图标表示，不直接将进程标成“已停止”。死锁数大于 0 时使用红色文字告警，为 0 时显示“未检测到死锁”，未上报时显示“无数据”。
- SVG 图有可读名称和摘要，每张图提供折叠的数据表，保证键盘和读屏用户能取得数值；正文和控件对比度、焦点、触控区域沿用第 11.7 节规范。
- 小于 768 px 时摘要卡两列、图表单列，tooltip 限制在视口内；页面本身不横向滚动，只有确实需要的数据表可独立横向滚动。

#### 11.8.5 进程展示与链路/指标联动

- “进程”页按服务分组展示实例，列为语言、PID、主机、运行时、环境、启动时间、最近上报时间和数据状态；点击实例打开详情抽屉，并提供“查看指标”和“查看相关链路”。
- 数据状态使用“数据活跃 / 数据延迟 / 无数据”，依据 `last_seen_ms` 和实际上报节奏判断，不使用“在线/离线”冒充进程探活。进程注册存在但没有指标时，指标页明确提示“尚未收到该实例指标”。
- 进程详情可展示 `agentVersion`、`maxHeapBytes` 和已掩码的 `vmOptions`；不得从 `payload_json` 额外还原或展示系统属性、环境变量和未掩码敏感值。
- 从指标或实例进入链路时，使用“参与服务/实例”条件而不是“根服务”条件，并带上当前时间窗，确保下游实例也能找到经过它的链路。
- 从 trace 摘要或选中 span 进入指标时，带上该节点的 `service + instance`，时间窗默认为全链起止时间前后各 5 分钟；链路 epoch 微秒转指标 epoch 毫秒时下界向下取整、上界向上取整，避免截断边界点。
- 页签、服务、实例、时间范围和自动刷新状态写入 URL；刷新、前进/后退和复制链接后恢复。仍兼容 `#trace=<id>` 的链路分享入口。

#### 11.8.6 HikariCP 连接池与获取超时

- Java 探针默认不织入连接池。启用 `pointcut.hikari=true` 时只增强带超时参数的实现方法，避免无参入口重复记录。首次借用时按对象身份登记，每个 JVM 最多 16 个弱引用。采样时清退已关闭或已回收的池。只接受 1–64 位逻辑名，格式为 `[A-Za-z0-9][A-Za-z0-9_.-]{0,63}`，无效、重名或不可读时分配 `pool-N`。不持有连接，不引入 Hikari 依赖。
- 每池固定 32 个计数槽，线程按 ID 选槽，完成时只更新该槽。采样线程逐槽汇总并清零，在锁外读取池状态和组装数据。复用原指标批次，连接状态是采样瞬时值，获取次数、失败、超时与最长耗时按完成区间统计。读取异常跳过该池，不影响 JVM 指标。
- 有活动父节点时，失败或达到 `hikari.slow.ms`（默认 100）的获取生成 `hikari` EXIT，每个父节点最多 32 条。仅标记池名、超时状态及必要的异常类型和去除消息的栈。获取和随后执行的 JDBC 为同级，连接池节点不参与慢 SQL 排名。
- 运行指标页只在有池数据时显示池选择、摘要和两张图。按超时次数、等待线程峰值、最长获取耗时降序选池。按需展开已采样请求，固定时间范围并暂停刷新。Rust 查询 `GET /api/pools/waits` 要求服务、实例和池名，时间窗默认最近一小时，按节点结束时间筛选，按耗时、开始时间、Trace ID、Span ID 降序游标分页，默认 25 条、最多 100 条。复用查询权限、租户隔离与审计，不新增表。
- Rust 的 `hikari_timeouts` 规则按服务和实例合计窗口内所有池的超时次数。只比较有效样本，实例完全无样本时不自动恢复。事件跳转到触发窗口，优先显示超时最多的池并筛选超时请求。Java 收集端只展示已有指标，隐藏新增查询与规则控件。

### 11.9 实施顺序

| 阶段 | 内容 | 完成标志 |
|---|---|---|
| M9-1 | 准备 DuckDB JDBC 离线依赖；抽取存储接口和 DTO | 离线构建通过，旧 JSONL 实现行为不变 |
| M9-2 | schema、单写批量事务、幂等写入、四类数据 DuckDB 查询 | 重启后数据仍在，重复上报不重复，现有上报链路不改 |
| M9-3 | JSONL 导入、按 traceId 聚合的筛选/游标 API、跨服务详情 DTO、单实例指标时间查询和进程 lastSeen | 导入计数可核对，旧 API 调用兼容，链路聚合、参数、分页和指标边界测试通过 |
| M9-4 | 视觉令牌、链路列表、顶部摘要、Call Tree/Call Map、节点详情/瀑布工作区、JVM/多运行时指标、进程页、联动、响应式和 URL 状态 | 桌面与移动端视觉检查通过；浏览器完成真实查询、翻页、左树/右图联动、Call Map、图表交互和错误状态 |
| M9-5 | 并发、重启、迁移、性能及全量回归 | 达到第 11.10 节验收标准，结果写入进度文档 |

每阶段完成后再更新进度文档，不能把“设计完成”记为“功能完成”。

### 11.10 验证与验收

**正确性：**

- 沿用现有 M1–M4、M7、M8 真实请求回归，Node → Java → Java、Python → Java → Java 仍为同一 traceId、正确的 8 个 span 和 EXIT 父子关系。
- 同一消息重复写入两次，数据库和 API 均只有一份；一批消息中的 trace 与 spans 要么全部可见，要么全部不可见。
- 收集端停止并重启后，链路、指标、事件和进程仍可查；不需要读取原 JSONL。
- 条件组合、边界时间、空结果、非法参数、页大小上限和连续游标分页均有测试；下一页无重复、无遗漏。
- 同一跨服务 traceId 在列表中只有一行，服务数、span 数和错误状态覆盖所有服务；展示根选择稳定，下一页不因聚合而重复或漏项。
- `participantService + participantInstance` 能找到下游实例参与的链路，且不与展示根服务筛选混用。
- 详情保留每个 span 的服务和实例，多根、孤儿 span、重复数据有明确处理。

**指标与联动：**

- 用真实 Java 上报核对堆/非堆、每个 GC 标签、线程、类加载和 CPU 的时间、标签、原值及单位；接口返回值与页面 tooltip 一致，Node.js、Python 不出现伪造的 JVM 图表。
- 构造多个实例、缺测点、未知 nonheap max、超过 100% 的 CPU、无死锁字段和旧请求后返回等样本，验证实例隔离、断线、空状态及响应竞态处理。
- 用 GC 累计值正常增长、进程重启后归零和窗口首点样本核对差分；不得出现负次数、负耗时或重启后重复累计。
- 指标到下游实例链路、trace 到对应实例指标的双向跳转保留正确时间窗；微秒到毫秒转换不丢边界点，URL 刷新和前进/后退可恢复。
- 1 小时和 24 小时查询分别核对快照排序、20000 上限和 `truncated` 提示；浏览器抽样后的图形极值不能偏离原始数据。
- 指标查询由同一条 SQL 选取最新快照并关联指标点，返回快照按时间升序。空字符串和缺失语言表示同一个未知语言快照。

**迁移：**

- 用包含重复行和坏行的 JSONL 样本验证断点续传、去重和错误报告。
- 导入前后核对各类计数和抽样内容；原 JSONL 的大小与哈希不变。
- 导入失败不删除旧数据，重新导入不增加重复记录。

**页面：**

- 在真实浏览器验证链路筛选、翻页、自动刷新、顶部摘要、Call Tree 折叠/搜索、左树与右侧详情/瀑布联动、Call Map 边关系、错误定位、复制链接和前进/后退；两条真实 8-span 链必须完整呈现。
- 验证详情不显示无数据的“代码栈”“日志”页签，响应码缺失时不伪造 200，错误页只展示真实 error 信息。
- 在真实 Java、Node.js、Python 实例上验证指标选择、图例开关、tooltip、GC 次数/耗时切换、数据表、自动刷新和进程详情；历史范围不自动刷新，切换实例不会被旧响应覆盖。
- 在 1440×900、1280×800 和 390×844 视口分别检查链路列表/详情、Java 指标、多运行时指标、进程页、空状态和错误状态截图：布局无重叠、正文无横向滚动、令牌一致、焦点清楚；M9-4 完成前必须经过视觉检查，不能只凭功能测试通过收尾。
- 用包含 HTML 特殊字符的 URL、SQL、错误文本、指标标签和进程字段验证不会注入 DOM。
- 断网、停止收集端或存储不可用时出现错误提示，已有链路详情和成功指标图表不被空白页替换。

**本地性能基线（可调，不作为生产承诺）：**

- 构造 5 万个 trace 对象、约 40 万个 span，以及多个实例的指标点后执行测试；指标至少覆盖单实例连续 24 小时、带多个 GC 标签的样本。
- 常用链路列表、单条详情和单实例最近 1 小时指标查询各重复 100 次，在本机记录 P50/P95；初始目标均为 P95 小于 500 ms。24 小时指标查询单独记录响应大小、P50/P95 和浏览器绘制耗时，未达标时先保留真实结果再调整方案。
- 写入期间持续查询，不出现长锁、损坏或丢失；写入失败必须能通过响应和计数观察到。
- 将数据量、依赖版本、查询耗时和构建结果写入 `progress.md`，不能只写“性能正常”。

### 11.11 实施前置条件与默认取舍

- DuckDB JDBC 离线依赖已在 M9-1 解决并完成离线构建；M9-2 持久化已实现，下一步按 M9-3 至 M9-5 验收表补齐证据，不得改用 H2、SQLite 或其他存储。
- 当前优先做本地单机收集端，不为未来集群提前引入外部服务。
- 链路详情第一版一次返回单条 trace 的全部 span；出现超大链路后再增加 span 分页，不限制或截断当前本地验证数据。
- 不默认开启自动清理，不默认双写，不删除 JSONL。
- M9 是当前优先迭代；M5、M6 的既有范围和前置条件不变。

### 11.12 生产模式中的 Java 异常片段

Java 通过 span 的 `tags.error`、`tags.error.type`、`tags.error.stack` 提供异常信息。探针设置 `error.capture.messages=false` 时省略异常及 cause 的自由文本，保留异常类型和有界的调用帧。默认兼容旧配置。接收侧拒绝日志只输出上报类别、HTTP 状态和受控原因码。参数和样例见 [收集端生产参数与异常采集](production-ingest.md)。

### 11.13 Rust Collector 访问控制与日志脱敏

7072 启动时要求独立的上报、只读和管理凭据。HTTP 中间件先校验权限，再进入消息解码、查询或修改操作。控制台登录把令牌换成限时、进程内会话，API 客户端可直接使用 Bearer。Rust Collector 在应用 ERROR 验证通过后、队列提交前执行字段白名单和脱敏，内嵌 DuckDB 和 Quack 共用这条路径。查询历史 ERROR 时也执行脱敏，磁盘中的旧记录仍按留存策略管理。

状态接口记录从启动开始的队列深度与字节预算使用峰值。应用 ERROR 日志、访问日志和 span 按既有 Trace ID 与 Span ID 关联。部署参数与压测复现命令见 [收集端生产参数与异常采集](production-ingest.md#rust-collector-试点)。

### 11.14 HTTPS、租户隔离与审计

Rust 7072 在进程内终止 HTTPS。服务端把具名凭据解析为租户、角色和凭据 ID，浏览器会话继承相同身份。中间件把对应租户的 Collector 状态交给业务路由，所有查询、上报、告警和留存操作因而使用同一个租户的数据库连接。嵌入式 DuckDB 对每个租户单独分配文件，`default` 继承既有单租户库路径。相同的 Trace ID、Span ID 或规则 ID 可以出现在不同租户。各租户共享进程资源总预算，管理路由只操作所属租户。

上报鉴权在读取和解压请求体之前执行。HTTP/1 请求被提前拒绝且请求体尚未读完时，Rust 服务端返回 `Connection: close`。客户端应使用新连接发送下一次请求。HTTP/2 响应不带此头。

登录、退出、查询与管理请求写入独立的 JSONL 审计文件。管理请求有同步记录的开始与完成阶段，使用同一个请求 ID。审计字段使用受控的路由模板和身份标签，业务内容与凭据留在审计文件之外。审计文件由宿主机保管，跨租户存储与长期容量验收独立开展。

本地审计文件由一个专用线程顺序追加。同租户的已就绪查询连续合并，最多 32 条，保持原始 JSONL 边界和入队顺序。同步操作、没有租户计时信息的记录以及不同租户均分开处理。无定时攒批，写成功才逐条确认。最多 128 个待审计请求，写入队列另有 128 条硬上限。请求异步等候写入确认，排队时不占用查询用的阻塞线程。管理意图写入并同步后才执行操作。已入队记录在连接关闭后仍继续处理。发生文件错误时停止写入，排队中的请求和后续需要审计的请求均无法获得成功确认。不同租户仍共享这个文件和写线程。

状态接口按租户提供固定空间的阶段统计 `storageTiming`，分别测量遥测写行、提交、后台检查点、等待查询、执行查询、等待审计、每条审计执行、合并后的文件追加与同步。每阶段记录完成时间和耗时峰值，区分内部接收端已关闭的已提交请求与客户端丢失 HTTP 回执。统计不包含请求正文、身份和 SQL。内嵌库完整状态另以 `writeStalls` 返回写行、提交和后台检查点每阶段最近 64 次耗时达到 20 ms 的结束时间及耗时。轻量状态只返回聚合数据。详见[分阶段定位超时](production-ingest.md#分阶段定位超时)。

### 11.15 证书热轮换与集中审计归档

Collector 支持从版本化证书目录加载私钥和证书链。发布工具先验证目标名称、证书链、证书生命周期和密钥，再更新同一文件系统上的目录指针。进程对同一版本同时加载密钥和证书，读到完整有效的配置后原子替换 TLS 握手配置。已有连接由原 TLS 会话继续承载。生产域名和颁发链由环境提供。

审计归档进程独立于 Collector 请求线程。按源文件身份及字节偏移识别完整审计段，带上连续范围、当前摘要和上一段摘要，提交到具有 S3 Object Lock COMPLIANCE 的对象版本。S3 返回的版本、内容校验和与保留期限确认后更新游标。上传重试沿用相同对象键，条件写入避免覆盖。已归档版本受集中保留策略保护，源文件和游标使用受保护卷，未归档窗口由本地容量及告警策略管理。权限、轮换和 24 小时验收流程见 [收集端生产参数与异常采集](production-ingest.md)。

长测把客户端回执、最终入库计数、状态采样和换证分开验收。模拟负载各流按租户和换证窗口有界保存失败样本，不写认证信息和请求内容。每个租户分别核对链路、节点及两类日志。即使某次超时后入库成功，业务流仍判失败。计数差异本身不应阻止收尾验证。

### 11.16 OTLP/HTTP 接入

Rust Collector 可开启独立 OTLP/HTTP 监听端口，复用 HTTPS、证书轮换、租户绑定和写入背压。入口解析 OpenTelemetry 的 Traces、Logs 与 Metrics 请求，支持 Protobuf 和规范 JSON，均可使用 gzip。同一批有效记录作为一个请求交给租户写队列，事务提交后返回确认。格式错误、部分记录拒绝和临时过载分别按 OTLP 响应语义处理。

OTLP Span 以稳定的独立片段写入，按 Trace ID、服务、实例和 Span ID 去重。同一链路可分批和乱序抵达，原 Span ID 与父节点 ID 保留。列表从现存 Span 计算合计和是否出错，非入口的子片段仍可查阅，独立入口和根片段用于请求概览及告警。状态页的链路计数按不同 Trace ID 统计。

OTLP Logs 接收带关联 ID 的请求日志和 ERROR、FATAL 应用记录，投影到已有日志表。HTTP 状态和异常字段按 OpenTelemetry 语义映射。结构化错误正文与异常堆栈在提交前脱敏，关联 ID 保留。通用日志索引和 gRPC 接入后续独立实施。 [OTLP 规范](https://opentelemetry.io/docs/specs/otlp/)


OTLP Metrics 支持 Gauge、Sum 与显式 Histogram。租户由上报凭据确定。写入复用每租户解码配额和写队列，解码结束后释放解码配额，写队列继续按规范化字节数和批次数限制。同一租户的旧协议及 OTLP 共用解码槽位。槽位耗尽后按槽位数限制等待人数，等候期间不主动读取请求体，最多等待 100 ms。写队列与解码等待分别计数。指标以服务、实例、名称、原始纳秒时间与序列指纹去重。指纹含指标类型、单位、Scope 名称和版本及规范化标签。缺少实例 ID 时依次尝试主机名与 `otlp`。指标入库时注册实例，已有探针的进程详情优先。

`otlp_metric_points` 保留纳秒时间、整数原值、累计方式和直方图桶。保留清理覆盖该表，旧指标表和 JSONL 导入路径沿用原结构。`/api/metrics` 返回合并快照，OTLP 点附带 `otlp` 字段，64 位纳秒值、整数和桶计数使用十进制字符串。控制台按实际 Scope 与标签分序列绘制 JVM 堆内存、线程、CPU 及 HTTP 请求量和耗时。HTTP 累计桶仅在基线可确定且连续时作差，Delta 桶直接使用。跨断点、起点不可确定或桶定义改变时留空，P95 展示命中有限桶的上界。 [OpenTelemetry 指标数据模型](https://opentelemetry.io/docs/specs/otel/metrics/data-model/)

## 12. 告警事件生命周期

同一规则对每个服务独立评估。首次越线生成事件，触发值、阈值、窗口、严重性和触发时间按当时的规则保存。持续越线沿用该事件。判断使用指标原始精度，控制台按单位格式化显示。

| 状态 | 进入条件 | 后续处理 |
|---|---|---|
| 待确认（firing） | 有样本且达到触发条件 | 可以人工确认，或在后续有样本的窗口内恢复 |
| 已确认（acknowledged） | 人工确认打开的事件 | 保留首次确认时间，持续越线继续沿用同一事件 |
| 已恢复（resolved） | 有样本且当前窗口指标已回到阈值正常侧 | 记录评估时间，再次越线时创建新事件 |
| 已关闭（closed） | 停用、删除或变更规则的服务、指标、比较条件或窗口，或升级时归档历史重复事件 | 保留触发记录和关闭时间 |

没有对应服务的窗口样本时保留原状态。每 30 秒的后台评估与人工评估、规则变更、确认及静默操作在租户内串行执行。规则变更和事件关闭在同一事务提交。模式 v1 升级到 v2 时，已有遥测表保持原结构，对旧的打开事件按规则和服务保留最新一条，历史重复或已失效的事件标记为已关闭。

Rust 内嵌模式默认从同一 DuckDB 实例增加一个告警连接，仅写告警相关表。遥测合批与保留清理仍走原写线程。评估读取事务快照，执行期间新提交的样本留待下一轮评估。告警队列最多执行一项，另有 `MINI_ALERT_QUEUE_CAPACITY` 个等待席位（默认 8，最大 256）。排队取消释放席位，已派发任务持有席位直到事务结束。设为 0 时与 Quack 模式一样共用原写队列，Java 保留原调度。状态监测使用同一租户查询权限访问 `GET /api/system/status?light=true`，只读进程内计数器，不占 DuckDB 查询连接。默认接口继续返回精确行数和文件大小。详见[告警队列与写入耗时](production-ingest.md#告警队列与写入耗时)。

控制台「系统与存储」读取现有状态响应，按租户展示批次及独立告警队列的排队与执行耗时、峰值和异常计数。手机端上下排列，尚无耗时样本显示破折号，旧接口缺少字段时隐藏区块。刷新失败保留上一次数据并提供重试。

`GET /api/alerts` 支持可选 `status`、`limit`（1–500）和 `before`（上页返回的 `nextCursor`）。事件按触发时间和 ID 降序排列。响应中的 `firingCount` 始终是全库待确认总数。控制台每页 25 条；新事件按触发时保存的窗口跳转到错误链路、相关链路或服务指标。旧事件没有窗口快照时，跳转范围取触发前一小时。


### 7072 智能异常检测与离线评估边界

内嵌 DuckDB 复用租户库的 `traces` 根服务摘要，按开始时间聚合完整分钟。查询端走普通读队列，保留链路专用容量。页面一次返回 30 个完整分钟。SQL 只取当前窗口和三个 24 小时间隔的历史窗口，先聚合再比较每个点之前的相近流量分钟。前三天各取同时段前后两分钟，共至少 9 个可比点且三天都有数据才用周期基线，缺少时回看前 60 分钟。额外计算前三个观测点，让跨页确认、历史回放与单点评估保持一致。延迟和错误率按各自的中位数与中位绝对偏差估计上限。低样本、冷启动和断流返回未知。见[阈值与复测](production-ingest.md#adaptive-alerts)。

选中一分钟时才加载成功和失败样本、脱敏慢 SQL 分组及根因候选。实例与 SQL 指纹分别比较该分钟和前 10 分钟的调用均值与错误率。按估算新增错误数、额外耗时返回前五项，每项附样本 Trace ID 和 Span ID。跨服务候选要求同一租户的下游 ENTRY 与调用方 EXIT 具有相同 Trace ID，且入口 parent_id 等于出口 span_id。排除本地服务、数据库出口以及调用方范围内重复的出口标识。下游按入口所在分钟计算，调用方出口检索额外放宽前后各一分钟。按直接下游服务比较入口耗时和错误率，可在同一分钟继续下钻，不在后台递归扫描调用图。应用日志经现有查询页按服务、时间和可选 Trace ID 读取。

故障传播按需加载。取当前服务当前分钟按 Trace ID 排序的前 128 个报错片段，去重后只读取前后各放宽一分钟的入口和非数据库出口，最多 4096 个节点。超过节点上限时放弃最后一条不完整链路。每条链路内根据出口所属服务、实例和根节点定位调用方，再按唯一出口 ID 关联下游入口。只保留双方入口和出口均报错的边。从所选服务分别追溯祖先和下游，方向独立，避免扩展到兄弟分支。访问集合避免环路，同一链路对同一服务对只计一次。影响范围按服务和服务内实例分别去重，包括所选服务。按距所选服务的跳数、失败链路数展示最多 12 条关系，截断时提示部分结果。同一分钟的证据只用于排查。管理用户可显式配置单服务动态规则，沿用 30 秒调度、告警事务和事件去重。每轮按服务共用上一完整分钟的检测结果，事件保存实际值与触发上限。大幅超限即时触发，较小变化按不同的完整分钟确认。前两个分钟内出现延迟弱信号时降低当前延迟上限。错误率需要前两个分钟内一次强信号或两次弱信号才降低上限。缺数据保持状态，连续两个有效正常点恢复。新到的迟报数据可能改变页面重算值。未修改上报、存储结构及 Java、Quack 后端能力。

[DuckDB-ML 对照实验](duckdb-ml-aiops.md)仅在独立进程运行，默认使用原生 SQL。实测 `ml` v0.2.3 的模型可跨同进程内的独立数据库访问。收集端保持现有告警规则和租户边界。未来若引入候选模型，每个任务进程只接触单租户聚合快照，训练、评估及扩展安装均不进入采集和告警执行路径。

### 基础设施缺测与规则查询

普通阈值规则在缺少数据时保持状态。Rust 新增单独的 `infra_missing` 规则，按租户、基础设施服务和实例匹配。v2 的 `alert_rules` 加入可空 `instance` 列，已有规则保持空值。规则创建与编辑使用管理权限，指定七类基础设施服务之一、一个完整实例 ID、1 到 1,440 分钟窗口、`operator="<"` 与 `threshold=1`。切换目标、停用或删除规则会关闭原事件。

首次评估检查整个历史窗口。对所有启用的实例缺测规则，先以最长窗口限定扫描范围，再按目标计算不晚于评估时刻的最新 OTLP 指标时间，用各规则自己的窗口比较。窗口包括两端。没有样本的目标生成待确认事件，已打开的目标保持状态；收到窗口内的任意指标样本后，下次评估将事件转为已恢复。进程注册、日志、链路、过期点与未来时间点不作为恢复依据。只对明确配置的目标执行检查。门限为零样本，监测的是实例整体停报，不能判断单个指标是否缺失或机器是否宕机。

`GET /api/alerts?view=badge` 只返回租户待确认计数和功能开关。告警中心在事件分页参数外加 `ruleLimit=25`，规则按创建时间与 ID 倒序独立分页，每页 1 到 100 条。下一页的 `ruleBeforeMs`、`ruleBeforeId` 来自 `nextRuleCursor.ms` 和 `nextRuleCursor.id`。可选 `ruleQ` 按名称、服务、实例、消费组、主题或指标标识做不区分大小写的字面量子串匹配。传 `watchService` 和 `watchInstance` 时额外返回该目标的 `watchRule`，优先启用且较新的规则，便于从实例直接编辑。省略 `ruleLimit` 保留原全量规则响应。Java 版不展示未支持的规则、搜索及翻页控件。

#### 主机采集源独立停报

- 保留整实例 `infra_missing`。新增 `infra_host_missing` 与 `infra_process_missing`，仅适用于指定的 `infra.host` 实例。操作符、阈值、窗口和权限沿用实例规则。来源标识复用规则的 metric 字段和事件生命周期。切换来源会关闭旧事件。带 `ruleLimit` 的规则查询可在 `watchService`、`watchInstance` 外传 `watchMetric`，按来源查找该实例原规则。能力标志为 `hostSourcesSupported`。
- 同一次评估按最长窗口扫描目标的 OTLP 指标，取整体与每种来源的最新时间。未启用来源规则时跳过标签与元数据解析。来源必须有非负数值。主机样本匹配 host.yaml 中 CPU、内存、文件系统、磁盘和网络 9 个指标之一，核对 Contrib hostmetricsreceiver 的 scraper scope 与 Gauge/Sum 类型。进程样本只取 scope 为 `mini-apm.linux`、单位为 By 的 `process.memory.usage` Gauge，验证 PID 和进程摘要格式。不要求当前应用注册仍存在。一个实例中同类型的任一样本即可恢复对应来源。
- 采集状态页单独调用 `GET /api/metrics?view=hostSources&instance=…&fromMs=…&toMs=…`，与告警共用来源判断，忽略未来时间。每来源最多 30 个时段，窗口含两端。返回每个非空时段的起始序号、指标点数和最后采样时间，界面不拉取原始标签。空时段表示没有对应样本，不能据此断定采集进程或机器停止。事件跳转使用触发时刻与规则窗口。详见[接入和验证](../mini-apm/deploy/infra/README.md#host-data-sources)。

### Kafka 消费组积压

Rust 对每个租户的 `infra.kafka` 使用稳定的集群实例 ID。由独立的 Contrib 接收器读取分区数和每个消费组在各主题分区上的积压。只转发两种 OTLP 指标，沿用现有队列、指标表和保留期。页面不拉取所有分区的原始标签。SQL 先对不同的标签集合解析一次，选中目标后再聚合。列表按每对消费组和主题的最新采样查询，详情及告警共用相同的完整性检查。

按纳秒对齐单次积压采样，匹配同一集群和主题在该时刻及之前 90 秒内最近一次分区数。预期 N 个分区时，须恰有 N 条明细、分区号覆盖 0 到 N−1 且每个值是非负整数。否则总量及最大值为空。完整采样计算总积压、最大分区积压和对应分区号。图表在采样不完整或间隔超过 90 秒时断开。列表与摘要以所选窗口末端判断新鲜度。

- `GET /api/metrics?view=kafka&instance=…&fromMs=…&toMs=…` 使用现有查询权限，时间单位为毫秒。列表以消费组、主题升序排列，`q` 做不区分大小写的字面子串查询。默认 25 行、最多 100 行，续页传末行的 `afterGroup` 和 `afterTopic`。同时给出 `group` 和 `topic` 时精确查询曲线，最多返回最新 2,000 个点，按时间升序。两种响应均用 `hasMore` 标明是否截断。
- `kafka_lag` 规则固定服务 `infra.kafka`，支持大于、大于等于。按租户、规则、集群、消费组和主题独立判定。每轮批量评估最近一次采样，须在规则窗口内且不超过 90 秒。最新样本不完整或缺失时保持事件状态，不回退到此前完整样本。没有启用规则时跳过分区扫描。
- v2 的 `alert_events` 追加可空 `consumer_group`、`topic`。控制台从事件回到原触发窗口。原始变化流和可投递变化流均包含 `consumerGroup`、`topic`，转发器可按这两个字段精确匹配。维护期沿用服务和实例范围。

#### Kafka 单组缺测

`kafka_missing` 是独立规则。v2 的 `alert_rules` 增加可空 `consumer_group` 和 `topic`，配置使用 `service=infra.kafka`、精确的 `instance`、`consumerGroup`、`topic`，条件为完整采样数小于 1。窗口支持 1 至 1,440 分钟，包含两端。只有源时间在窗口内且按上文分区检查得到有效总量的采样才计入，积压为 0 也有效。仅有主题元数据、同集群其他组的点、其他主题的点、部分分区或未来样本均不能恢复事件。重复收到过期数据不会重置窗口。首次评估包含已有数据。规则停用、删除或修改目标关闭原事件。告警状态、静默、通知路由和权限复用现有机制。

每次评估先查询最大窗口，没有启用规则则跳过。仅对受监控的集群扫描时间范围内的两种指标，对匹配的组与主题按采样时刻检查分区，再取最近完整采样与各规则窗口比较，一次合并所有状态变化。控制台用 `kafkaMissingSupported` 决定是否展示入口。规则分页同时传 `watchService=infra.kafka`、`watchInstance`、`watchGroup`、`watchTopic` 以精确查找现有规则。仅传服务和实例仍查整个集群的 `infra_missing`。查看告警证据时锁定原集群、组、主题和触发窗口。

### 数据库实例峰值告警

- Rust 通过 `databaseAlertsSupported` 开放 PostgreSQL 连接数、MySQL 已连接和运行中线程数三种规则。服务和实例必须精确匹配。[规则与指标对照](../mini-apm/deploy/infra/README.md#database-alerts)。复用 OTLP、现有告警表、生命周期与租户权限，不增加常驻任务。使用 `watchService`、`watchInstance`、`watchMetric` 获取已有规则，省略指标仍查询停报规则。
- 未启用时只查询规则表。已启用时以最长窗口限制时间范围，按服务、实例、指标对目标去重并分配本次查询内的数字编号。仅匹配目标的读数参与聚合，按编号与毫秒时间分组后才关联各规则，避免同目标多条规则导致重复计数。时间窗包含两端，排除未来值。判定峰值时忽略无效读数。若最新读数无效、重复、超过 90 秒或窗口无读数，该规则本轮不变更状态。一次合并触发和恢复。
- 指标页使用已有快照计算读数和峰值，显示各自时刻。连接数和线程数图使用整数刻度。`mysql.threads` 的 `kind=created` 单独成图，保留其他序列。事件保存首次越线值，跳转到触发时的实例和时间窗。迟到样本或保留期清理会影响后续查看的曲线。

### Redis 实例告警与通知

Rust Collector 给 v2 的 `alert_events` 增补可空的 `instance` 列。原服务规则沿用空实例。Redis 规则固定使用 `infra.redis`，按租户、规则和实例独立触发、确认及恢复。同一评估周期只为每个不同的窗口长度读取一次 Redis 聚合。控制台从事件快照恢复触发时的起止毫秒和实例。

`GET /api/metrics?view=redis&service=infra.redis&instance=cache-a&fromMs=…&toMs=…` 聚合窗内的累计计数。每个区间的两端都须在窗口内。同一实例、指标、序列、累计起点的相邻样本相减。同毫秒歧义、计数倒退、相隔超过 90 秒或命中和未命中区间不匹配时，对应差值无效。命中率取有效区间的命中总数除以总访问次数，乘 100；无访问时返回 null。淘汰数独立求和。图表最多返回最近 20,000 个点，汇总使用全窗口。最新区间无效或最新样本距评估时间超过 90 秒时，相应告警保留原状态。

`GET /api/redis/calls?instance=cache-a&fromMs=…&toMs=…` 在用户点击时查询当前租户中起始时间落在窗口内的 Redis 数据库出口 Span，按耗时降序最多取 20 条。OTLP 客户端必须显式上报匹配的 `mini_apm.redis.instance`。控制台用 Trace ID、应用服务、实例和 Span ID 定位调用。关联只表示访问过该目标，不推断故障原因。

`GET /api/alerts?view=changes&fromMs=…&toMs=…&limit=100` 返回本租户事件的触发、恢复和关闭记录。确认操作不产生通知。分页固定首次返回的 `toMs`，下页使用末行 `changedAtMs` 作为 `fromMs` 并传 `after=<marker>`。可选的独立转发进程只读取查询接口，Webhook 故障不占用写入线程。通知按至少一次投递设计，接收方须按幂等键去重。部署和补发见[基础设施指南](../mini-apm/deploy/infra/README.md#redis-alerts)。

### 维护静默和通知路由

租户库新增 `alert_silences`。管理角色向 `POST /api/alerts/silences` 提交 `service`、可选 `instance`、维护原因 `reason`、可选开始毫秒 `startMs` 和整数时长 `minutes`。省略开始时间时由写入线程确定起点。限制未来 90 天内开始、持续 1 分钟至 7 天，拒绝同一目标重叠或相接的窗口（409）。冲突检查与插入由单写线程在同一事务完成。`DELETE /api/alerts/silences/{id}` 记录取消时间，保留计划起止时间。已结束、已取消或其他租户的 ID 返回 404。读权限通过 `GET /api/alerts/silences` 查进行中和待生效的安排，`history=1` 查到期和取消记录。按创建时间和 ID 倒序，`after` 传上一页的 `nextCursor`。沿用管理和查询审计。

原始 `view=changes` 不变。转发器加 `delivery=1` 获取可投递变化。时间区间左闭右开。按事件快照里的服务和实例匹配，触发与结束都落在同一窗口时不通知。其他落在静默内的变化顺延至窗口结束或取消。响应保留 `changedAtMs`，增加 `notifyAtMs`。翻页以末行 `notifyAtMs` 作为下一页 `fromMs`，并带 `after=<marker>`，固定首次请求的 `toMs`。静默不改变事件生命周期、角标和原始审计，无法撤回窗口开始前的通知。

转发器每租户最多 8 条接收路径。各路径用独立线程和 HTTPS 客户端，固定地址的 SQLite 进度按收集端、租户和接收 URL 的摘要区分，轮值路径按稳定组名区分。按事件快照字段精确匹配，多个目标可同时命中。网络投递期间不持有数据库锁。每次尝试记录时间、租户、接收器名称、事件 ID、阶段、轮内尝试序号和 HTTP 状态，成功回执与历史记录在一个事务中提交。只保留最近 10,000 条本地尝试。旧转发器使用原始变化流，启用静默时须升级。详见[部署指南](../mini-apm/deploy/infra/README.md#alert-routing-and-silences)。

### 未确认告警自动升级

升级是转发器按接收器计算的通知阶段，不修改事件状态、待确认角标或原始变化流。每条路径可选 `escalateAfterMinutes`，范围 1 至 10,080 分钟。每次扫描以收集端当前时间为准。触发时间落在静默窗口内时，起点顺延至静默结束或取消。截止时间为起点加该路径的延迟。如果截止时或实际检查时处于静默，须等解除后再检查。各级独立，不依赖前一级的 HTTPS 响应。

- 只读接口 `GET /api/alerts?view=escalations&minutes=5` 沿用租户鉴权与查询审计，按事件 ID 升序列出到期且仍待确认的事件，接收方匹配在转发器本地执行。每页最多 100 条，以 `nextCursor` 作为 `after`。加 `ids` 可批量复核本租户最多 100 个逗号分隔的事件，此时不带分页参数，也会返回已解除静默的恢复或关闭记录。未到期、静默中、已确认未结束的事件不返回。
- 独立转发器每次投递及重试前按 ID 复查，确认已发生时取消尚未发出的升级。最后一次查询至 HTTP 请求之间存在并发窗口。请求正文包含阶段、延迟、原触发时间、升级到期或结束时间，以及静默顺延后的时间。接收器按独立的幂等键执行去重。
- 本机 SQLite 新增 `escalated(stream,event_id)`。成功投递升级后，在同一事务中写入尝试记录与待跟踪事件。回执独立于普通通知的 5 分钟重查区间和最近 10,000 条尝试。按每批 100 条检查结束状态，只有成功收到升级且仍符合路由的接收器才收到结束消息。成功发送结束消息或结束时不再匹配后释放回执。状态文件中断、损坏或更换接收地址后的边界见[部署指南](../mini-apm/deploy/infra/README.md#escalation-for-unacknowledged-alerts)。

### 告警轮值

独立 Python 转发器在每条接收路径中选择固定 `webhookFile` 或一个 `rotation`。每个轮值组占一个轮询线程、一个 HTTPS 客户端和一个进度流，组内 1 至 32 名成员共用 CA。普通和升级路径的筛选、静默以及确认语义保持一致。采集探针、收集端数据库和查询协议不变。排班配置在转发器本机，重启加载。[部署与离线预览](../mini-apm/deploy/infra/README.md#on-call-rotations)

- `_on_call.py` 用 IANA 时区的星期和钟面分钟查最近一次交班点，跨周循环。重复或跳过的小时按当地钟面计算。临时替班使用有 UTC 偏移的绝对时间，左闭右开，优先于周表。拒绝重复交班点、重叠替班、未知成员、重复地址和无时区的替班时间。`--preview-at` 使用相同算法，离线读取配置和地址文件，无需查询令牌或状态库。
- 首次触发和升级分别按 `notifyAtMs` 选择成员，已静默的事件使用可投递时间。历史重放使用当前配置。轮值流摘要包括收集端、租户、组名和是否升级。更换班次不会创建新游标。Webhook 正文加 `onCall.rotation` 与 `onCall.member`，历史接收人字段记录 `组名/成员名`。SQLite 新增 `assigned(stream,event_id,member)`，仅保存成员标识，与成功回执在同一个事务中写入。它独立于普通事件的五分钟重扫和一万条投递历史上限。
- 结束通知仅发给已成功接收对应首次通知且仍匹配的成员。交班和重启后按持久化成员名查最新地址，成功发送后清理。没有首次回执的结束事件不发。原成员已从配置删除时保留回执并报告失败，避免转给他人。接收方仍应按幂等键去重。未收到成功回执前修改历史排班可能改变后续重试的目标。
- 一条轮值路径内依次处理。某成员重试耗尽时，轮内跳过该成员剩余通知，继续处理其他成员。同组其他成员可能等待前一人的在途请求或退避。普通路径本轮有失败时保留旧游标，下次使用成功回执去重。独立接收路径继续并行执行。

### 基础设施指标

独立 OpenTelemetry Collector Contrib 实例使用每目标配置抓取主机、kubelet 或中间件，只转发该配置列出的指标。上报复用 Rust 的 OTLP/HTTPS 租户凭据、写队列、DuckDB 与查询 API。服务名分为 `infra.host`、`infra.kubernetes`、`infra.kafka`、`infra.redis`、`infra.postgresql`、`infra.mysql`、`infra.nginx`。实例 ID 标识采集目标；Pod 的 UID 用于区分重建前后的资源。

控制台从当前租户的进程注册信息筛选基础设施实例，支持名称搜索、类型过滤和每页 50 个实例。详情复用指标时间窗、图表和原始数据表；主机 CPU 按状态显示百分比，Pod/节点 CPU 以实际核数显示，内存和文件系统以字节显示。NGINX 请求计数展示累计值。Rust 接口 `GET /api/processes?view=infrastructure` 在租户数据库中查询这七种服务。可选 `service` 精确过滤类型，`q` 按不区分大小写的实例名子串过滤。按 `(service, instance)` 升序取一页及额外一条，以 `hasMore` 指示是否可继续；下一页带上上一页末行的 `afterService` 和 `afterInstance`。缺少其中一个参数时返回 HTTP 400。默认页大小为 50，最大 100。每行只返回 service、instance 和 lastSeen。上报刷新 lastSeen 不会改变已有实例的排序；翻页查询各自读取当时的注册清单。

直接进入基础设施列表、查看一个指定实例的指标均按需取数。Rust 进程页、指标选择器和其他服务筛选框共用 `/api/processes` 的查询视图。

| view | 读取内容和顺序 |
| --- | --- |
| services | 当前租户去重后的服务名，按名称升序返回 |
| directory | 实例、语言、PID、主机、运行时与最近上报时间；按服务及实例分页 |
| instances | 仅服务名和实例名；按所选服务、实例名关键词及同一游标分页 |
| detail | 按服务与完整实例名取一条详情；省略实例时选该服务最近上报的一条，时间相同时按实例名排序；未找到时返回 `process: null` |

进程列表和指标选择器每页默认 50 条，上限 100 条。实例详情展开后读取，当前页计数仅指本页。指标页能保留直接链接里的历史实例，按同一服务搜索或翻页时，点查询后才切换图表。Java Collector 继续提供原注册清单，共享页面缓存并在本地筛选分页。未指定视图的 API 保留原响应。


#### 主机设备指标与告警

Rust 通过告警能力字段 `hostIoSupported` 启用主机设备页。主机概览使用 `GET /api/metrics?view=hostOverview&service=infra.host&instance=…`，只加载 CPU 利用率、内存和文件系统用量。省略视图仍可读回原始计数器。应用探针不采设备数据。独立的 [host.yaml](../mini-apm/deploy/infra/host.yaml) 每 30 秒抓取白名单指标，复用 OTLP 表与写队列。

- `GET /api/metrics?view=hostIO&instance=…&kind=disk|network` 在当前租户按实例和时间窗查询。默认最近一小时，可指定毫秒 `fromMs` 和 `toMs`。目录按 I/O 字节计数的标签先聚合再解析设备名，忽略空名。按设备名升序分页，`q` 是忽略大小写的字面子串，`after` 是上页末设备名，每页默认 25 条，最多 100 条。指定 `device` 后不能同时传 `q` 或 `after`。详情按采集时间升序返回最近 3,000 点，超限时 `truncated=true`，界面标明摘要峰值的取样范围。
- 只对匹配单位的非负、单调、累计 Sum 换算。设备详情先按实例和标签文本预筛。带转义的 JSON 保留到精确匹配，避免漏掉引号、反斜杠或 Unicode 转义的设备名。用一次多路径提取读取设备与方向，精确匹配后再批量提取元数据字段。详情和告警共用这段 SQL，按指标和采样纳秒时间判重。速率为计数差除以真实秒差。查询向前多取 90 秒作为首点基线。时间间隔超过 90 秒、采集起点或序列变化、同点多个序列、计数回退时速率为空。磁盘耗时以同一 scope、起点与相同采样区间的耗时增量除以操作次数增量，换算成毫秒。零次操作留空。网卡错误及丢包单位为次/秒和包/秒。
- 规则和事件表各增加可空的 `device`。仅 `infra.host` 的确切实例和设备可设规则。吞吐指标为 `host_disk_read_mib_s`、`host_disk_write_mib_s`、`host_net_receive_mib_s` 和 `host_net_transmit_mib_s`，耗时为 `host_disk_read_ms` 和 `host_disk_write_ms`。评估与详情共用换算逻辑，评估使用整个窗口，不受详情展示上限影响。最新点须在 90 秒内且有效，否则原状态不变。按窗口峰值与阈值作 `>` 或 `>=` 比较。事件、通知、升级和回跳保留设备名。[接入和复核](../mini-apm/deploy/infra/README.md#host-io)

#### Linux 进程与应用实例

Java、Node.js 和 Python 探针在注册时可提供 `linuxProcessId`，取 `SHA256(boot_id:pid_namespace:pid:start_ticks)` 的小写十六进制摘要。命名空间使用 `/proc/self/ns/pid` 链接文本，启动时钟取 [proc_pid_stat(5)](https://man7.org/linux/man-pages/man5/proc_pid_stat.5.html) 第 22 字段。此标识用于区分 PID 复用和不同命名空间内的同号进程，不作为认证凭据。不可读时省略，不影响既有注册。只查询租户当前注册，摘要重复或 PID 不一致均不关联。

- [独立采样器](../mini-apm/deploy/infra/README.md#linux-process-metrics)每轮最多 64 个显式目标，打开每个 PID 目录后相对读取。仅保留上一轮时钟和 CPU 计数，用第 14、15 字段之和的增量除以每秒时钟数及单调时间差。回退、首次或间隔超过 90 秒时不报 CPU。RSS 为第 24 字段乘页大小，线程数取第 20 字段。文件描述符扫描到第 65,537 项时放弃该项指标。每轮仅发一个 gzip OTLP/HTTP JSON 批次，最多 256 点，无本地重试队列。
- Rust 复用租户 OTLP 表和现有写队列。仅关联 `infra.host`、scope `mini-apm.linux` 的非负 Gauge。标签为 `process.pid` 和 `mini.process.id`。四项指标为 `mini.process.cpu.cores`、`process.memory.usage`、`process.thread.count` 和 `process.unix.file_descriptor.count`。
- `GET /api/metrics?view=hostProcesses&instance=…` 以 RSS 样本列出进程。默认近一小时，支持毫秒 `fromMs`、`toMs`。按摘要排序，`after` 传上页末摘要，默认 25 条，最多 100 条。`q` 按服务、实例和 PID 忽略大小写做字面搜索。用 `processId` 替代目录筛选参数读取详情，按时间升序返回最近 3,000 点，超限标记 `truncated`。超过 90 秒断开曲线，窗口末尾过期的当前值留空。跳转到实例指标和链路保留窗口。
- `GET /api/metrics?view=processHost&service=…&instance=…` 以同一规则反查主机。唯一时返回 `matched` 和 `target`，否则为 `no_match` 或 `ambiguous`。不按主机名或单独 PID 回退。Java Collector 保留原界面能力。

#### Pod 与应用链路

Rust Collector 保存 OTLP ResourceSpans 上的 `k8s.pod.uid`、`k8s.namespace.name`、`k8s.pod.name`、`k8s.cluster.name` 和 `k8s.node.name` 供 Span 查询使用。链路详情通过 `GET /api/traces/{traceId}/spans/{spanId}/pod?service=…&instance=…` 打开请求时段的 Pod 指标。查询在登录租户内定位应用 Span，读取其 UID 和时间，并用已知的命名空间、Pod 名、集群和节点约束 infra.kubernetes 的实例。时间窗为 Span 开始前至结束后各 5 分钟，以毫秒查询。

只有窗口内存在 Pod CPU 或内存工作集样本且唯一匹配时，接口才返回 `matched`、完整实例名和时间范围。Span 不存在返回 HTTP 404；缺少 UID、无样本、匹配不唯一分别返回 `missing_uid`、`no_samples`、`ambiguous`。已下线的实例仍可按保留的指标查询。
