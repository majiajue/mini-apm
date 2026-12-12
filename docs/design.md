# mini-apm 设计文档（本地验证版）

> v0.6。M0–M4、M7、M8 已完成并通过本地验证；M5、M6 待实施；M9-1/M9-2（DuckDB 依赖与持久化实现）已完成并通过真实请求和重启恢复验证，本机源码已有 M9-3 迁移/查询和 M9-4 页面，完整验收待补。实施进度以 `progress.md` 为准。v0.2 增加多语言支持，v0.3 确定 DuckDB 存储和链路页面升级方案，v0.4 补充跨服务链路聚合、JVM/多运行时指标和进程联动展示设计，v0.5 按参考界面明确 Call Tree/Call Map 与节点工作区布局。v0.6 增加第 12 节告警事件生命周期。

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
| JDBC | H2 的 `JdbcPreparedStatement` 和 `JdbcStatement` 的 `execute*` 方法（MySQL 驱动可选） | SQL 文本、绑定参数、耗时、影响行数、异常、数据库地址 |
| HTTP 出口 | `sun.net.www.protocol.http.HttpURLConnection` 的 `getInputStream` 和 `getOutputStream`，与博睿增强的是同一个类 | URL、方法、状态码、耗时、异常；连接前注入 `traceparent` |

JDBC 第一期不统计查询返回的行数，那需要包装 `ResultSet`，放到扩展里。

Tomcat 在请求级 Valve 完成时收集同步响应状态，覆盖 Servlet 抛错后由容器设置的 500。Servlet 拦截保留首次异常和 cause 堆栈，错误页分发复用原请求的上下文。通用 Servlet 回退遇到异常且响应尚未提交时省略状态码。异步 Servlet 完整生命周期待支持。请求属性 `mini.apm.trace_id` 和 `mini.apm.span_id` 可供访问日志关联。

启用 `log.correlation.enabled` 后，Java 探针在同步 Servlet 调用期间通过应用类加载器访问 SLF4J MDC，以相同字段写入关联 ID。正常返回和异常退出均恢复进入调用前的 MDC 值。Rust Collector 接收从结构化日志提取的有界 ERROR 事件，按 `(trace_id, span_id, event_id)` 去重。请求日志和应用日志通过独立接口与同一 Span 关联。

### 5.4 调用上下文与采样

- 每个线程一个 span 栈。入口压栈，出口弹栈；入口 span 结束时整条调用链完成。
- traceId 是 32 位十六进制，spanId 是 16 位。
- 跨进程用 W3C 的 `traceparent` 头，入口提取，出口注入；下游的直接父节点是本次 EXIT span，不是调用方的 ENTRY span。
- Java、Node.js、Python 都以“单调钟 + 启动偏移”生成 epoch 微秒时间戳，共用瀑布图时间轴，同时避免系统校时影响耗时。Java 在启动时用 `Instant.now()` 和单调钟取样区间的中点校准偏移。
- 同一 `HttpURLConnection` 内重入 `getInputStream()` 时不重复创建出口 span；埋点处理期间启用重入抑制，避免读取状态码形成递归。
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

- 进程内有界队列，默认 8192 条，满了丢弃并计数，不阻塞业务线程。
- 导出线程每 `flush.interval.ms`（默认 5 秒）或攒够 `batch.size`（默认 200 条）发一次。
- 发送失败按指数退避重试，超过次数后丢弃并计数。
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
| Node.js | 代码首行 `require('mininode')` 或 `NODE_OPTIONS=--require`（对齐 loader 统一注入的思路） | 包裹 `http.createServer` 的 listener | 包裹 `http/https.request` | `AsyncLocalStorage` |
| Python | `PYTHONPATH` 指向探针目录，`sitecustomize.py` 自动加载 | 包裹 `BaseHTTPRequestHandler.handle_one_request` 和 `send_response` | 包裹 `http.client.HTTPConnection.request/getresponse`（urllib 底层同路） | `threading.local` |

两者都实现：traceparent 提取/注入、采样（先全采）、进程注册（`language` 字段区分）、基础运行时指标（堆内存、CPU、线程数）、5 秒批量 gzip 上报。导出请求自身带重入保护，不会被自己的埋点捕获。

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
| `metric.interval.ms`、`flush.interval.ms`、`batch.size`、`queue.capacity` | 5000、5000、200、8192 | 节奏与容量 |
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
- Rust Collector PoC 与 Java Collector 共用探针 HTTP 契约、DuckDB 表结构和控制台 HTML，独立配置端口和数据目录。内嵌模式通过 `duckdb-rs` 在同一个 DuckDB 实例上创建读写连接，写线程使用 Appender 装入临时表，在同一事务合并并检查重复内容。Quack 使用两条独立会话和分段 SQL，失效会话在下一次读写时恢复。Rust 另外限制并发解压和队列中待处理遥测的解压字节数，保持原有提交确认和 503 重试语义。见 [Rust Collector 试点](production-ingest.md#rust-collector-试点)。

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

Rust 内嵌收集端按租户复用有界读连接池，SQL 与响应编码在阻塞线程上执行。链路列表先按筛选条件和游标排序选取最多 `4 × (limit + 1)` 个候选片段，再从候选链路的全部片段确定根节点。只有根节点落在候选集的链路才进入结果页。候选不足以证明存在下一页时，对完整筛选范围重新求页。Span 数、错误标记及参与服务数按最终页的 Trace ID 聚合。同一时间戳按 Trace ID 降序翻页。指标查询按固定字段逐快照编码。普通字符串引用当前行的文本，带转义的字符串由解码器还原。标签和 OTLP 元数据继续支持嵌套 JSON，响应沿用原来的字段顺序、空值和截断语义。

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
- “详情”页显示 HTTP（`http.method`、`http.url`、`http.status_code`）、JDBC（名称中的 SQL、`db.type`、`db.url`、`db.rows`）、`error` 和服务实例；原始 JSON 默认折叠。“错误”页只展示已上报的 error 文本，未采集堆栈时明确说明，不伪造代码栈。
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
| Python 运行时 | `py.threads`、`proc.cpu.percent`、可选 `py.rss.kb` | Windows 没有 `py.rss.kb` 时隐藏 RSS 卡片；该值来自 `ru_maxrss`，Linux 上按 KiB 转为字节并标为“峰值 RSS”，不能冒充实时 RSS |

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

登录、退出、查询与管理请求写入独立的 JSONL 审计文件。管理请求有同步记录的开始与完成阶段，使用同一个请求 ID。审计字段使用受控的路由模板和身份标签，业务内容与凭据留在审计文件之外。审计文件由宿主机保管，跨租户存储与长期容量验收独立开展。

### 11.15 证书热轮换与集中审计归档

Collector 支持从版本化证书目录加载私钥和证书链。发布工具先验证目标名称、证书链、证书生命周期和密钥，再更新同一文件系统上的目录指针。进程对同一版本同时加载密钥和证书，读到完整有效的配置后原子替换 TLS 握手配置。已有连接由原 TLS 会话继续承载。生产域名和颁发链由环境提供。

审计归档进程独立于 Collector 请求线程。按源文件身份及字节偏移识别完整审计段，带上连续范围、当前摘要和上一段摘要，提交到具有 S3 Object Lock COMPLIANCE 的对象版本。S3 返回的版本、内容校验和与保留期限确认后更新游标。上传重试沿用相同对象键，条件写入避免覆盖。已归档版本受集中保留策略保护，源文件和游标使用受保护卷，未归档窗口由本地容量及告警策略管理。权限、轮换和 24 小时验收流程见 [收集端生产参数与异常采集](production-ingest.md)。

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

没有对应服务的窗口样本时保留原状态。每 30 秒的后台评估与人工评估共用 DuckDB 单写队列。规则变更和事件关闭在同一事务提交。模式 v1 升级到 v2 时，已有遥测表保持原结构，对旧的打开事件按规则和服务保留最新一条，历史重复或已失效的事件标记为已关闭。

`GET /api/alerts` 支持可选 `status`、`limit`（1–500）和 `before`（上页返回的 `nextCursor`）。事件按触发时间和 ID 降序排列。响应中的 `firingCount` 始终是全库待确认总数。控制台每页 25 条；新事件按触发时保存的窗口跳转到错误链路、相关链路或服务指标。旧事件没有窗口快照时，跳转范围取触发前一小时。
