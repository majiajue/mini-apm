# AGENTS.md

本文件适用于当前工作区及所有子目录。开始修改前先阅读项目进度和相关设计，不要只依据对话中的旧状态。

## 项目入口

- 主工程：`mini-apm/`
- 使用说明：`mini-apm/README.md`
- 总体设计：`docs/design.md`
- 实施进度：`docs/progress.md`
- 博睿安装包分析产物：`bonree_extract/`、`bonree_java/`、`bonree_list/`、`_tools/`，不属于 mini-apm 主构建

修改代码前先读 `docs/progress.md`，再读 `docs/design.md` 中与任务相关的章节和 `mini-apm/README.md`。如果子目录新增更具体的 `AGENTS.md`，同时遵守对应范围的约定。

## 目录与职责

- `mini-apm/bootstrap/`：Javaagent 入口和隔离类加载器。
- `mini-apm/bridge/`：挂到 bootstrap 的桥接层，被增强的 JDK 类通过它调用探针。
- `mini-apm/agent-core/`：ASM 字节码增强、调用链、指标、缓冲和导出。
- `mini-apm/collector/`：JDK HttpServer + Jackson 收集端、查询 API 和单 HTML 页面。
- `mini-apm/demo/`：`demo-order` 与 `demo-stock` 两个 Spring Boot 演示服务。
- `mini-apm/node-agent/`、`mini-apm/python-agent/`：零外部依赖的 Node.js 和 Python 探针及演示服务。
- `mini-apm/loader/`：M6 的 Linux `LD_PRELOAD` loader 源码，当前未完成 WSL 验证。
- `mini-apm/scripts/`：离线构建、探针组装、服务启停和验证脚本。
- `target/`、`dist/` 是构建或组装产物；修改其来源代码或组装脚本，不只改产物。`data/`、`logs/` 是本地运行数据，不当作源码修改或清理。

## 当前真实状态

- M0–M4、M7、M8 已完成并通过本地真实请求验证。
- M9-1、M9-2 已完成并通过离线构建、真实 HTTP、真实探针和重启恢复验证；M9-3 至 M9-5 未实施。
- 当前代码默认使用 DuckDB `mini-apm/data/mini-apm.duckdb`，不默认双写 JSONL，重启后四类数据仍可查询；原 JSONL 尚未迁移，只在 M9-3 只读导入。
- 当前 7070 收集端和四个演示服务已重启并运行 DuckDB；`start-all.sh` 会先等待收集端就绪再启动探针。原 JSONL 哈希在重启和真实请求后保持不变。
- 当前页面仍是原单 HTML，不是设计中的新版链路、指标和进程页面。
- DuckDB JDBC 已固定为 `2.0.1.0`，官方 SHA-256 为 `3f55cea5cac918c8b4f0519be019f2323fffbdc482dfcd5f73f54189ba9ad5ce`；Maven 实际仓库为 `D:/maven/repository`，显式组装使用 `$HOME/.m2/repository`，两处均已放入校验过的构件。
- M5、M6 待做；安装 WSL 编译工具或 JRE 前必须单独获得用户确认。

## 工程约束

- 环境为 Windows + Git Bash，JDK 17、Maven 3.8.1；依赖只能按现有离线环境核实，不假设公网仓库可用。
- Maven 使用 `mvn -o -llr`。新增依赖前检查项目 POM、已有 imports 和本地 Maven 缓存，并同步显式组装脚本。
- 收集端保持 JDK HttpServer + Jackson；页面保持单 HTML、原生 JavaScript/SVG，不引入 CDN 或前端框架。
- 前端必须遵循 `docs/design.md` 第 11.7、11.8 节的视觉令牌、布局、组件、指标语义、响应式和可访问性规范，不能只交付功能正确但粗糙的默认表格；完成前必须进行桌面与移动端视觉检查。
- 保持现有 gzip JSON 上报协议兼容。链路数据使用 epoch 微秒，指标和进程时间沿用 epoch 毫秒。
- 跨服务 `traceparent` 必须指向本次 EXIT span；同一连接重入和探针自身导出不得生成重复 span。
- 不上报系统属性和环境变量；JVM 参数中的 password、secret、token、key 等敏感值必须掩码。
- DuckDB 目标文件默认为 `mini-apm/data/mini-apm.duckdb`。原 JSONL 只读迁移并保留，不默认双写、不自动删除历史数据。
- 未经用户要求，不修改博睿原始安装包、ZCode 会话记录或已有分析证据。

## 修改与文档同步

- 代码风格跟随所在文件，不引入无关重构或新依赖。
- 修改行为后，同步检查并更新 `docs/design.md` 中受影响的说明。
- 每个实施阶段完成后更新 `docs/progress.md`：修改内容、实际执行的命令、验证结果、失败项和下一步。
- “设计完成”“代码完成”“构建通过”“端到端通过”分别记录；未实际验证不得标为完成。
- 不提交或推送 Git，不安装 WSL 软件，不删除原始 JSONL、数据库或分析产物，除非用户明确要求。

## 构建与验证

在主工程执行：

```bash
cd mini-apm
bash scripts/build.sh
java -cp "agent-core/target/agent-core.jar;bridge/target/bridge.jar;dist/agent/lib/asm-9.7.1.jar" mini.apm.agent.selftest.SelfTest
```

本地服务脚本：

```bash
bash scripts/start-all.sh
bash scripts/stop-all.sh
```

服务端口：collector 7070、demo-order 8081、demo-stock 8082、node-demo 8083、py-demo 8084。脚本会按端口停止已有演示进程，重启前确认不会影响用户正在进行的其他验证。

代码变更至少执行对应构建和自测；链路变更还要发真实 Node → Java → Java、Python → Java → Java 请求，验证：

- 同一 traceId 下两条链各为正确的 8 个 span。
- JDBC、HTTP 出口、下游 ENTRY 的服务归属和父子关系正确。
- 下游父节点为对应 EXIT span，无重入噪声 span，跨语言时间顺序正确。
- M1 隔离、M2 指标与进程、M3 异常和慢请求不得回归。

页面变更必须使用真实浏览器验证筛选、分页、详情、错误状态和既有交互；存储变更必须额外验证重复写入、重启恢复、JSONL 迁移计数和原文件不变。不能只以 import、编译或静态检查代替端到端验证。

## 完成汇报

说明实际修改的文件、执行过的验证及结果、仍未完成的前置条件。测试失败或无法验证时明确写出，不把目标设计描述成当前实现。
