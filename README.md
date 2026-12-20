# mini-apm · Self-hosted APM and distributed tracing

**English** · [简体中文](README.zh-CN.md) · [Quickstart](#quickstart) · [OpenTelemetry](#choose-a-collector) · [Log search](#application-log-search) · [Benchmarks](#duckdb-query-benchmark)

mini-apm is an open-source application performance monitoring tool for **Java, Node.js and Python**. Follow a request across services, compare HTTP and SQL timings, and inspect the stack trace behind a 500. An embedded **DuckDB** database stores telemetry in the collector, so the local demo needs no separate database server.

![A Node.js request calls two Spring Boot services. Eight spans show HTTP and JDBC timings in the trace waterfall.](docs/images/distributed-trace-en.png)

This demo request took **26.9 ms**. The order service spent **21.6 ms** calling inventory. The two JDBC operations inside inventory took 436 μs and 1.08 ms. That leaves most of the inventory request outside those queries, a useful place to investigate next.

## Quickstart

Use Bash, JDK 17+, Maven and curl. The build runs offline and requires the project dependencies and Maven plugins in your local cache. Node.js and Python 3 are optional for the cross-language examples. Use an isolated development machine with ports 7070 and 8081–8084 free. The stop script terminates listeners on those ports.

```bash
git clone https://github.com/majiajue/mini-apm.git
cd mini-apm/mini-apm
MAVEN_OPTS="-Dmaven.repo.local=$HOME/.m2/repository" bash scripts/build.sh
bash scripts/start-all.sh
curl -i 'http://127.0.0.1:8081/api/orders/1?fail=true'
```

**Expect HTTP 500.** Allow a few seconds for export. Open [Traces in the local console](http://127.0.0.1:7070/?lang=en#traces), select the failed `demo-order` request and open **Error**. The order service completed its SQL query and threw an `IllegalStateException` before calling inventory.

<details>
<summary>View the Spring Boot stack trace</summary>

![HTTP 500 in the order service with the completed SQL call, ServletException and underlying cause](docs/images/spring-boot-error-en.png)

</details>

To reproduce the waterfall above, run the Node.js example. The Python demo follows the same route through the two Java services.

```bash
curl http://127.0.0.1:8083/api/node
curl http://127.0.0.1:8084/api/py
```

Each trace should show three services and eight spans. Run `bash scripts/stop-all.sh` in the same directory when finished.

## Choose a collector

| Use case | Endpoint | What to expect |
| --- | --- | --- |
| Local demo | [Java collector on 7070](mini-apm/README.md#快速开始) | Distributed traces, exceptions, JVM metrics and processes |
| Team pilot | [Rust collector on HTTPS 7072](docs/production-ingest.md#rust-collector-试点) | Tenant isolation, audit logs, slow SQL, infrastructure monitoring and alerts |
| Existing OpenTelemetry SDK | [Optional HTTPS 4318 on the Rust collector](docs/production-ingest.md#otlphttp-接入) | OTLP/HTTP traces, application logs and metrics in Protobuf or JSON, with optional gzip |

Configure TLS and tenant credentials on the Rust collector and set `MINI_OTLP_PORT=4318`. Send OTLP/HTTP to `/v1/traces`, `/v1/logs` and `/v1/metrics` using the tenant's ingestion token.

For a self-hosted pilot, monitor `GET /api/system/ready` with each tenant's query credential. The embedded collector pauses new ingestion when the data volume runs low. A separate cold volume can pause archiving independently. Test [disk protection](docs/production-ingest.md#磁盘保护和就绪检查) and [offline backup and restore](docs/production-ingest.md#离线备份和恢复) before onboarding services.

## Application log search

Open `/#logs` on the Rust collector to search **TRACE through FATAL**, including startup messages and background jobs. Filter by service, instance, level and message. For Chinese logs, use dictionary segmentation, an incremental bigram index, all or any terms, and phrase exclusions.

- **Collect** with OTLP/HTTP or [ship application logs](docs/production-ingest.md#从应用日志文件接入) from Logstash JSON Lines. Add `--format text` for plain text and multiline stack traces.
- **Investigate** a message in **Context** to see nearby logs from the same instance. With both trace ID and span ID, jump to the matching call and inspect the request log and exception. You can also open related logs from a trace.
- **Manage storage** in the embedded collector. Search hot DuckDB rows and hourly Parquet archives together, refresh partitions online and [configure automatic tiering and retention](docs/production-ingest.md#自动冷热分层与保留周期). **System & storage** shows usage, compression samples and archive progress.

## Connect your application

The console and the Rust sign-in page support English and Simplified Chinese. Use the language selector to switch, or open `/?lang=en#traces` on your collector to share an English view. The following guides are in Simplified Chinese.

| Task | Guide |
| --- | --- |
| Trace Spring Boot HTTP and JDBC calls or propagate trace context from Node.js and Python to Java | [Agents and demo services](mini-apm/README.md#快速开始) |
| Trace native Node.js Fetch, ASGI applications and HTTPX async requests | [Setup and verification](docs/production-ingest.md#nodejs-fetch-与-python-asgi) |
| Rank SQL by P95, filter by duration or failure and open the database span or its PostgreSQL or MySQL metrics | [SQL fingerprints in the Rust collector](docs/production-ingest.md#慢-sql-与链路定位) |
| Alert on PostgreSQL and MySQL connection peaks or MySQL running threads, then inspect SQL during the incident | [Database alerts](mini-apm/deploy/infra/README.md#database-alerts) |
| Separate connection wait time from SQL execution and open the request behind a timeout alert | [Optional HikariCP monitoring](docs/production-ingest.md#hikaricp-连接池监控) · Set `pointcut.hikari=true` in `agent.conf`, restart the app and open **Runtime metrics**. |
| Send traces, application logs and metrics from an OpenTelemetry SDK using Protobuf or JSON, with optional gzip compression | [OTLP/HTTP ingestion](docs/production-ingest.md#otlphttp-接入) |
| Inspect JVM heap usage, thread counts, HTTP request counts and request duration histograms | [JVM and HTTP metrics](docs/production-ingest.md#从-java-上报-jvm-与-http-指标) |
| Match a failed span to its Tomcat access log and redacted application error | [Tomcat access logs](docs/production-ingest.md#将-tomcat-请求日志接入-7072) · [Application error logs](docs/production-ingest.md#将应用-error-日志接入-7072) |
| Deploy the Rust collector on port 7072 with HTTPS, tenant isolation and audit logging | [Rust collector deployment](docs/production-ingest.md#rust-collector-试点) |
| Measure P95 latency and peak collector memory while clients query DuckDB and events continue to arrive | [Concurrent query benchmark](docs/production-ingest.md#大数据量查询压测) |

For architecture and API details, see the [design document](docs/design.md). Dataset sizes, test conditions and measured results are in the [validation log](docs/progress.md).

To link SQL calls to database metrics, match the agent alias to the collector’s `MINI_INSTANCE`. For example, set `jdbc.target.orders-db=jdbc:postgresql://pg.internal:5432/orders` in `agent.conf` and use `MINI_INSTANCE=orders-db` for the PostgreSQL receiver. OTLP clients can set `mini_apm.db.instance` on the database span. Open **DB metrics** on a call to see five minutes on either side of it. From a PostgreSQL or MySQL chart, choose **Related SQL** to rank statements for the displayed instance and time window, filter by application service and open a trace.

Open **Infrastructure** to find monitored hosts, Kubernetes nodes and pods, Kafka, Redis, PostgreSQL, MySQL and NGINX instances. Select a target to inspect its metric history. [OpenTelemetry Collector profiles and Kubernetes DaemonSet](mini-apm/deploy/infra/README.md)

On Linux, [enable process sampling](mini-apm/deploy/infra/README.md#linux-process-metrics) to see CPU, resident memory, threads and open files for a Java, Node.js or Python instance. Open **Processes** on a host to jump to traces in the same time range.

Select a host and open **Disk I/O** or **Network** to see throughput, IOPS, mean operation time, errors and packet drops. [Set a device alert and inspect its triggering window](mini-apm/deploy/infra/README.md#host-io).

Open a host's **Data sources** tab to see when the host receiver and Linux process sampler last reported. [Monitor each source separately](mini-apm/deploy/infra/README.md#host-data-sources) so a working sampler cannot hide a gap in host metrics.

Use **Infrastructure → Missing data alert** to watch a specific host, Kubernetes instance or middleware target for a gap in OTLP metrics. [Setup and verification](mini-apm/deploy/infra/README.md#missing-metrics)

Open **Infrastructure → Kafka** to search by consumer group or topic. Check partition coverage, inspect lag trends and open the exact group from an alert. Use **Group missing data alert** to detect when one group stops reporting complete samples for a topic. [Kafka setup and verification](mini-apm/deploy/infra/README.md#kafka-consumer-lag)

The Rust collector evaluates cache hit rate and evictions per Redis instance. Open an alert to inspect its original time window and follow explicitly tagged client spans. [Redis alerts and optional HTTPS webhooks](mini-apm/deploy/infra/README.md#redis-alerts)

Route alerts by service, instance, rule, metric or severity. Use [escalation rules](mini-apm/deploy/infra/README.md#escalation-for-unacknowledged-alerts) to notify backup responders when an alert remains unacknowledged. [Preview weekly on-call rotations](mini-apm/deploy/infra/README.md#on-call-rotations) and arrange temporary shift coverage. Schedule maintenance in **Alerts → Silences** and inspect local webhook delivery attempts. [Routing and silences](mini-apm/deploy/infra/README.md#alert-routing-and-silences)

## Node.js Fetch and Python ASGI

From `mini-apm/`, start your Node.js service with `MINI_SERVICE=gateway node -r "$PWD/node-agent/mininode.js" /path/to/server.js`. The probe tracks HTTP(S) calls through native global Fetch until response headers arrive. It leaves the body stream for your application.

For FastAPI and other ASGI 3 applications, add `$PWD/python-agent` to `PYTHONPATH` and wrap the outermost application so the probe sees the response sent by the framework's error handler.

```python
from mini_python.asgi import TraceMiddleware
from my_service import app as application

app = TraceMiddleware(application)
```

The middleware uses the Python standard library. If you already use HTTPX, import `AsyncHTTPTransport` from `mini_python.httpx` and pass `transport=AsyncHTTPTransport()` when creating your `httpx.AsyncClient`. Carry over your proxy, connection limits and TLS settings to the transport. Each traced call sends its own exit span ID downstream.

Set `MINI_COLLECTOR` and `MINI_SERVICE` per application. The HTTP probes share a default queue limit of 2 MiB per process. Check `agent.export.dropped.capacity` for discarded telemetry during an outage. Run `python3 scripts/check-async-probes.py --output "$(mktemp -d)/async"` with Node.js, Python 3.9+, FastAPI, Uvicorn and HTTPX available to verify propagation locally.

## DuckDB query benchmark

### 10 million application logs with live writes and archiving

A local Rust collector on macOS arm64 started with **10 million logs and 1 million traces**. For 600 seconds, 32 HTTPS search clients queried rolling ten-hour windows alongside trace and anomaly queries. A separate load generator process sent two streams of 10 batches/s, each containing 32 logs or 32 spans. The collector archived 3 million logs to Parquet on the same internal drive.

| Measurement | Full run | During archiving |
| --- | ---: | ---: |
| Log batch write P95 / P99 | 15.41 / 20.59 ms | 14.29 / 37.90 ms |
| Span batch write P95 / P99 | 15.45 / 20.47 ms | 14.24 / 37.97 ms |
| Trace detail P95 | 6.21 ms | 7.14 ms |
| Log search P95 | 39.90 ms | 41.86 ms |

All 1,288,501 searches succeeded at **2,147 searches/s**. Collector RSS peaked at **466.84 MiB** across startup, warmup, load and idle samples. The queue peaked at three requests and drained without rejections or rollbacks. Hourly counts and hashes matched across hot and archived logs.

Write latency runs from scheduled submission through acknowledgment. Each stream had 600 batches per minute and 26, 27 and 27 in the three archive windows. With so few samples, archive P99 equals the slowest batch. The [previous runs](docs/progress.md#479-容量保护离线恢复与逐次归档验收2026-12-20) missed the 100 ms target. This local run isolated the writers from the search clients and kept the same collector build. Hardware and background activity affect results. [Reproduce the test](docs/production-ingest.md#固定速率滚动窗口) · [See the detailed results](docs/progress.md#480-独立定时写入进程与归档尾延迟复测2026-12-20)

### Trace lists and metrics

We loaded **150,000 traces, 1.2 million spans and 207,360 metric points** into a local Rust collector. With writes running, 32 clients requested different time windows. No requests were coalesced in either run.

| Measurement | Run 1 | Run 2 |
| --- | ---: | ---: |
| Mixed trace lists, trace details and one-hour metrics | 219.01 queries/s | 218.65 queries/s |
| Trace list P95 | 156.77 ms | 153.79 ms |
| Separate 24-hour metrics query P95 | 1.55 s | 1.57 s |
| Peak sampled collector RSS | 599.80 MiB | 659.48 MiB |

These figures describe a single-machine loopback test. Hardware, query range and concurrency all affect capacity. [Reproduce the benchmark](docs/production-ingest.md#大数据量查询压测) · [Test results](docs/progress.md#454-滑动时间窗查询离线部署与长测中断核验) · [Agent and collector memory limits](docs/agent-collector-memory.md) · [Feature comparison with Apache SkyWalking](docs/commercial-roadmap.md#apache-skywalking-1110-专项对比)

If you hit a slow query or an integration problem, [open an issue](https://github.com/majiajue/mini-apm/issues/new) with the version, environment, sanitized reproduction steps and expected result.

## Detect latency and error spikes

Open **Anomalies** on the Rust collector with embedded DuckDB. Select a service to compare its P95 latency and error rate with minutes at similar traffic levels. The daily baseline uses matching minutes from the last three days and falls back to the previous hour. Inspect a minute to rank possible causes by instance, SQL fingerprint and downstream service. Follow a sample trace to its logs. The impact view follows failed calls in both directions and counts the services and instances observed in the sample. Adaptive alerts wait for confirmation of smaller changes and two normal minutes before recovery. The view uses SQL on existing traces and needs no model server. [Detection rules and replay guide](docs/production-ingest.md#adaptive-alerts)

[Replay the DuckDB latency experiment](docs/duckdb-ml-aiops.md) to compare fixed thresholds, load buckets and regression on synthetic minute windows. The [standalone fixture](mini-apm/scripts/fixtures/AiopsBaseline.java) runs with SQL alone or the optional `ml` extension. The collector does not load the extension or send model-based alerts.

## License and commercial support

Original project code and documentation are available under the [GNU Affero General Public License v3.0](LICENSE) (`AGPL-3.0-only`). You may self-host the software and use it commercially under those terms. If you modify the program and users interact with that version remotely over a network, section 13 requires you to offer those users access to its corresponding source. Third-party dependencies retain their respective licenses.

For paid hosting, enterprise deployment, support or separate commercial licensing terms, contact the [maintainer](https://github.com/majiajue). Separate licensing covers the portions the maintainer owns or has permission to relicense.
