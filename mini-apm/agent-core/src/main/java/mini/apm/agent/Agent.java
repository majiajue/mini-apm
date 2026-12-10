package mini.apm.agent;

import mini.apm.agent.instrument.Transformer;
import mini.apm.bridge.Bridge;

import java.lang.instrument.Instrumentation;
import java.nio.file.Path;

/**
 * 探针核心入口，由 bootstrap 通过反射调起（运行在独立的 agent 类加载器里）。
 * M1 注入隔离 + M2 指标通路 + M3/M4 字节码增强（HTTP 入口 / JDBC / HTTP 出口）。
 */
public final class Agent {

    public static void premain(String serviceArg, Instrumentation inst, Path agentDir) {
        AgentConfig cfg = AgentConfig.load(agentDir, serviceArg);
        SimpleLog.init(agentDir.resolve("logs"), cfg.logLevel());

        SimpleLog.info("mini-apm agent starting: service=" + cfg.service()
                + ", pid=" + ProcessHandle.current().pid()
                + ", agentDir=" + agentDir
                + ", collector=" + cfg.collectorUrl());

        Exporter exporter = new Exporter(cfg);
        mini.apm.agent.trace.Tracer.init(cfg, exporter);
        Bridge.init(new AgentBridge());

        // 先注册 transformer 再启动导出：Exporter 首次 post 会加载
        // HttpURLConnection，那时织入必须已就位
        Path dumpDir = cfg.dumpDir().isEmpty() ? null : agentDir.resolve(cfg.dumpDir());
        inst.addTransformer(new Transformer(cfg::pointcutEnabled, dumpDir), true);

        exporter.start();
        exporter.enqueueProcessRegistration(ProcessInfo.buildJson(cfg));
        exporter.event("agent-start", "java agent started, service=" + cfg.service());

        MetricsCollector metrics = new MetricsCollector(cfg, exporter);
        metrics.start();

        Runtime.getRuntime().addShutdownHook(new Thread(() -> {
            SimpleLog.info("agent stopping");
            exporter.event("agent-stop", "java agent stopped, service=" + cfg.service());
            exporter.flushAndStop();
        }, "mini-apm-shutdown"));

        SimpleLog.info("mini-apm agent started (M1+M2+M3/M4: injection, metrics, http-server/jdbc/http-client)");
    }

    private Agent() {
    }
}
