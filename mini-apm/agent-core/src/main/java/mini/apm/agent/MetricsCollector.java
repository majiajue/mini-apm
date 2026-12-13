package mini.apm.agent;

import mini.apm.agent.trace.Tracer;
import mini.apm.agent.util.Ids;

import java.lang.management.ClassLoadingMXBean;
import java.lang.management.GarbageCollectorMXBean;
import java.lang.management.ManagementFactory;
import java.lang.management.MemoryMXBean;
import java.lang.management.MemoryUsage;
import java.lang.management.ThreadMXBean;
import java.util.List;
import java.util.concurrent.Executors;
import java.util.concurrent.ScheduledExecutorService;
import java.util.concurrent.TimeUnit;

/** JVM 指标采集（设计文档 5.5）：MXBean 轮询，默认 5 秒一次。 */
final class MetricsCollector {

    private static final int DEADLOCK_SCAN_THREAD_LIMIT = 2000;

    private final AgentConfig cfg;
    private final Exporter exporter;
    private ScheduledExecutorService sched;
    private long reportedDrops;
    private long nextWarning;

    MetricsCollector(AgentConfig cfg, Exporter exporter) {
        this.cfg = cfg;
        this.exporter = exporter;
    }

    void start() {
        sched = Executors.newSingleThreadScheduledExecutor(r -> {
            Thread t = new Thread(r, "mini-apm-metrics");
            t.setDaemon(true);
            return t;
        });
        sched.scheduleAtFixedRate(this::tick, 2, cfg.metricIntervalMs(), TimeUnit.MILLISECONDS);
    }

    private void tick() {
        try {
            exporter.emitMetrics(snapshot());
        } catch (Throwable t) {
            SimpleLog.debug("metrics tick failed: " + t);
        }
    }

    private String snapshot() {
        StringBuilder b = new StringBuilder(1024);
        b.append("{\"service\":").append(mini.apm.agent.util.Json.str(cfg.service()))
                .append(",\"instance\":").append(mini.apm.agent.util.Json.str(Ids.INSTANCE))
                .append(",\"language\":\"java\"")
                .append(",\"timestamp\":").append(System.currentTimeMillis())
                .append(",\"metrics\":[");

        boolean first = true;

        MemoryMXBean mem = ManagementFactory.getMemoryMXBean();
        MemoryUsage heap = mem.getHeapMemoryUsage();
        first = metric(b, first, "jvm.heap.used", heap.getUsed());
        first = metric(b, first, "jvm.heap.committed", heap.getCommitted());
        first = metric(b, first, "jvm.heap.max", heap.getMax());
        MemoryUsage nonHeap = mem.getNonHeapMemoryUsage();
        first = metric(b, first, "jvm.nonheap.used", nonHeap.getUsed());
        first = metric(b, first, "jvm.nonheap.committed", nonHeap.getCommitted());
        if (nonHeap.getMax() >= 0) {
            first = metric(b, first, "jvm.nonheap.max", nonHeap.getMax());
        }

        List<GarbageCollectorMXBean> gcs = ManagementFactory.getGarbageCollectorMXBeans();
        for (GarbageCollectorMXBean gc : gcs) {
            String name = gc.getName();
            if (gc.getCollectionCount() >= 0) {
                first = metric(b, first, "jvm.gc.count", gc.getCollectionCount(), "gc", name);
            }
            if (gc.getCollectionTime() >= 0) {
                first = metric(b, first, "jvm.gc.time", gc.getCollectionTime(), "gc", name);
            }
        }

        ClassLoadingMXBean cl = ManagementFactory.getClassLoadingMXBean();
        if (cl.getLoadedClassCount() >= 0) {
            first = metric(b, first, "jvm.classes.loaded", cl.getLoadedClassCount());
        }

        ThreadMXBean th = ManagementFactory.getThreadMXBean();
        int liveThreads = th.getThreadCount();
        first = metric(b, first, "jvm.threads.live", liveThreads);
        if (liveThreads < DEADLOCK_SCAN_THREAD_LIMIT) {
            long[] dead = th.findDeadlockedThreads();
            first = metric(b, first, "jvm.threads.deadlocked", dead == null ? 0 : dead.length);
        }

        java.lang.management.OperatingSystemMXBean os = ManagementFactory.getOperatingSystemMXBean();
        if (os instanceof com.sun.management.OperatingSystemMXBean sun) {
            double load = sun.getProcessCpuLoad();
            if (load >= 0) {
                first = metricD(b, first, "proc.cpu.percent", Math.round(load * 1000.0) / 10.0);
            }
        }

        ExportBuffer.Stats stats = exporter.stats();
        metric(b, false, "agent.export.batched.traces", exporter.batchedTraces());
        metric(b, false, "agent.export.pending", stats.pending());
        metric(b, false, "agent.export.bytes", stats.bytes());
        metric(b, false, "agent.export.peak.bytes", stats.peakBytes());
        metric(b, false, "agent.export.limit.bytes", cfg.queueBytes());
        metric(b, false, "agent.trace.truncated", Tracer.truncatedTraces());
        metric(b, false, "agent.trace.dropped.spans", Tracer.droppedSpans());
        metric(b, false, "agent.export.dropped.capacity", stats.capacityDrops());
        metric(b, false, "agent.export.dropped.oversize", stats.oversizeDrops());
        metric(b, false, "agent.export.dropped.send", stats.sendDrops());
        long now = System.currentTimeMillis();
        if (stats.dropped() > reportedDrops && now >= nextWarning) {
            reportedDrops = stats.dropped();
            nextWarning = now + 30000;
            SimpleLog.warn("export drops: capacity=" + stats.capacityDrops() + ", oversize="
                    + stats.oversizeDrops() + ", send=" + stats.sendDrops() + ", pendingBytes=" + stats.bytes());
        }
        HikariPools.snapshot(b);
        b.append("]}");
        return b.toString();
    }

    private static boolean metric(StringBuilder b, boolean first, String name, long value) {
        return metric(b, first, name, value, null, null);
    }

    private static boolean metricD(StringBuilder b, boolean first, String name, double value) {
        if (!first) {
            b.append(',');
        }
        b.append("{\"name\":").append(mini.apm.agent.util.Json.str(name))
                .append(",\"type\":\"gauge\"")
                .append(",\"value\":").append(mini.apm.agent.util.Json.num(value))
                .append(",\"labels\":{}}");
        return false;
    }

    static boolean metric(StringBuilder b, boolean first, String name, long value,
                                  String labelKey, String labelValue) {
        if (!first) {
            b.append(',');
        }
        b.append("{\"name\":").append(mini.apm.agent.util.Json.str(name))
                .append(",\"type\":\"gauge\"")
                .append(",\"value\":").append(value)
                .append(",\"labels\":");
        if (labelKey != null) {
            b.append('{').append(mini.apm.agent.util.Json.str(labelKey)).append(':')
                    .append(mini.apm.agent.util.Json.str(labelValue)).append('}');
        } else {
            b.append("{}");
        }
        b.append('}');
        return false;
    }
}
