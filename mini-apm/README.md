# mini-apm

本地 APM 最小闭环：Java（`-javaagent` 字节码增强）+ Node.js（`--require`）+ Python（`sitecustomize`）三种探针，共用收集端、数据模型和 traceparent 传播。设计见 `../docs/design.md`。

## 快速开始

```bash
cd mini-apm
bash scripts/build.sh      # 离线构建（mvn -o -llr）+ 组装 dist/agent
bash scripts/start-all.sh  # collector(7070) + demo-order(8081) + demo-stock(8082) + node-demo(8083) + py-demo(8084)
```

然后：

| 验证点 | 命令 |
|---|---|
| 控制台 | 打开 http://127.0.0.1:7070/ |
| M1 类隔离（bridge 可见、ASM/agent 不可见） | `curl http://127.0.0.1:8081/agent/check` |
| 下单链路（order → stock） | `curl http://127.0.0.1:8081/api/orders/1`，加 `?fail=1`/`?slow=1` 看异常与慢请求 |
| M2 指标入库 | `curl "http://127.0.0.1:7070/api/metrics?service=demo-order&limit=2"` |
| Node 跨语言 | `curl http://127.0.0.1:8083/api/node`，然后 `curl http://127.0.0.1:7070/api/traces?limit=5` |
| Python 跨语言 | `curl http://127.0.0.1:8084/api/py`，同上 |

停止：`bash scripts/stop-all.sh`。各进程日志在 `mini-apm/logs/`，探针日志在 `dist/agent/logs/agent.log`。

## 当前进度

- M0 骨架、M1 注入与隔离、M2 指标数据通路：已完成并通过本地验证
- M3 HTTP 入口、M4 JDBC/HTTP 出口与跨进程传播：已完成；Node → Java → Java、Python → Java → Java 均为同一 traceId，父子关系和时间轴已验证
- M7 Node 探针、M8 Python 探针：已完成并通过跨语言验证
- M9 DuckDB 存储与链路、指标页面：M9-1/M9-2 已完成并验证；默认使用 DuckDB `data/mini-apm.duckdb`，四类数据幂等写入且重启可查，不默认双写 JSONL；本机已有 M9-3 迁移/查询 API、M9-4 页面，完整验收和 M9-5 容量基线待补，详见 `../docs/design.md` 第 11 节和 `../docs/progress.md`
- M5 采样与开销、M6 Linux 自动注入（WSL）：待做；M6 需要先安装编译工具

## 告警值班

启动收集端后打开 [告警中心](http://127.0.0.1:7070/#alerts)。选择“待确认”处理新异常，确认后可从“已确认”继续跟踪。收集端每 30 秒评估一次，也可点击“立即评估”。窗口中有数据且恢复到正常范围后，事件转入“已恢复”。停用规则或调整阈值会将原条件下打开的事件归入“已关闭”。

列表支持按状态筛选和翻页，导航角标显示全局待确认数。历史事件的链路或指标按钮会打开触发时段。首次打开 v1 数据库时收集端会事务升级为 v2，历史重复事件仍可在“已关闭”中查询。

## 生产部署与接收压测

[生产参数与异常采集](../docs/production-ingest.md) 包含 DuckDB 持久卷、单实例部署、备份恢复、生产启动参数和 Java 异常配置。

构建后执行 `python3 scripts/benchmark-ingest.py`。脚本启动临时收集端并核对成功响应与数据库行数。传入 `--requests 50000 --warmup 0 --workers 32 --query-baseline` 可运行 5 万条链路和 24 小时指标查询基线。

默认存储仍是内嵌 DuckDB。需要隔离 Collector 和 DuckDB 进程时，可按 [Quack 试点](../docs/production-ingest.md#quack-试点) 配置可选后端。压测脚本 `python3 scripts/benchmark-quack.py --extensions <签名扩展目录>` 会创建临时存储和 Collector，核验批量提交、断线恢复和两个进程的 RSS 峰值。

## Rust Collector 试点

Rust Collector 默认在回环地址的 7072 端口使用 HTTPS，沿用探针数据格式和控制台 HTML。多租户使用独立的内嵌 DuckDB 文件，单租户可通过 `MINI_STORAGE_BACKEND=quack` 试用独立存储进程。安装、启动和对照测试命令见 [Rust Collector 试点](../docs/production-ingest.md#rust-collector-试点)。

Rust 内嵌 DuckDB 默认每租户复用 2 条读连接（`MINI_QUERY_CONNECTIONS`），查询与写入可同时进行。基准数据生成及并发读写测试见[大数据量查询压测](../docs/production-ingest.md#大数据量查询压测)。

7072 启动需要 TLS 证书、私钥及租户配置。每个租户配置上报、只读查询和管理凭据。Java、Node.js、Python 探针和两个日志采集脚本支持 `MINI_INGEST_TOKEN_FILE`。控制台以查询或管理令牌登录，登录、查询和管理请求写审计日志。应用 ERROR 日志在写入前脱敏。配置与持续混合压测命令见 [生产参数与异常采集](../docs/production-ingest.md#上报查询与管理鉴权)。

使用 `MINI_TLS_BUNDLE_DIR` 和 `scripts/publish-tls-bundle.py` 可以热轮换证书。`scripts/archive-audit-s3.py` 提供 S3 Object Lock 集中归档和链校验。`scripts/benchmark-rotation-soak.py` 可执行双租户 24 小时持续验收，并在运行中换证。

设置 `MINI_OTLP_PORT=4318` 后，标准 OpenTelemetry 客户端可以通过独立 HTTPS 端口上报链路、带关联 ID 的日志及指标。运行时指标页支持标准 JVM 指标和 HTTP 请求直方图。协议、鉴权与 [SDK 接入和混合压测命令](../docs/production-ingest.md#otlphttp-接入)见部署文档。
