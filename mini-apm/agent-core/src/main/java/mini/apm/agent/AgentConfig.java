package mini.apm.agent;

import java.io.IOException;
import java.io.Reader;
import java.nio.charset.StandardCharsets;
import java.nio.file.Files;
import java.nio.file.Path;
import java.util.Properties;

/** 配置：-javaagent 参数里的服务名优先，其余来自 agent 目录下的 agent.conf。 */
public final class AgentConfig {

    private final String service;
    private final String environment;
    private final String collectorUrl;
    private final String collectorAuthorization;
    private final double samplingRate;
    private final int slowThresholdMs;
    private final int metricIntervalMs;
    private final int flushIntervalMs;
    private final int batchSize;
    private final int queueCapacity;
    private final String logLevel;
    private final String dumpDir;
    private final java.util.Properties props;

    private AgentConfig(String service, String environment, String collectorUrl, String collectorAuthorization,
                        double samplingRate, int slowThresholdMs, int metricIntervalMs,
                        int flushIntervalMs, int batchSize, int queueCapacity, String logLevel,
                        String dumpDir, java.util.Properties props) {
        this.service = service;
        this.environment = environment;
        this.collectorUrl = collectorUrl;
        this.collectorAuthorization = collectorAuthorization;
        this.samplingRate = samplingRate;
        this.slowThresholdMs = slowThresholdMs;
        this.metricIntervalMs = metricIntervalMs;
        this.flushIntervalMs = flushIntervalMs;
        this.batchSize = batchSize;
        this.queueCapacity = queueCapacity;
        this.logLevel = logLevel;
        this.dumpDir = dumpDir;
        this.props = props;
    }

    public static AgentConfig load(Path agentDir, String serviceArg) {
        Properties p = new Properties();
        Path conf = agentDir.resolve("agent.conf");
        if (Files.isRegularFile(conf)) {
            try (Reader r = Files.newBufferedReader(conf, StandardCharsets.UTF_8)) {
                p.load(r);
            } catch (IOException e) {
                System.err.println("[mini-apm] read agent.conf failed: " + e);
            }
        }
        String service = (serviceArg != null && !serviceArg.isBlank())
                ? serviceArg : p.getProperty("service", "unknown-service");
        return new AgentConfig(
                service,
                p.getProperty("environment", "local"),
                p.getProperty("collector.url", "http://127.0.0.1:7070"),
                readCollectorAuthorization(agentDir, p),
                d(p, "sampling.rate", 1.0d),
                i(p, "slow.threshold.ms", 800),
                i(p, "metric.interval.ms", 5000),
                i(p, "flush.interval.ms", 5000),
                i(p, "batch.size", 200),
                i(p, "queue.capacity", 8192),
                p.getProperty("log.level", "info"),
                p.getProperty("dump.dir", ""),
                p);
    }

    private static String readCollectorAuthorization(Path agentDir, Properties p) {
        String configured = p.getProperty("collector.token.file", System.getenv("MINI_INGEST_TOKEN_FILE"));
        if (configured == null || configured.isBlank()) return null;
        try {
            Path path = agentDir.resolve(configured.trim());
            if (Files.isRegularFile(path)) {
                try (var input = Files.newInputStream(path)) {
                    byte[] raw = input.readNBytes(257);
                    String token = new String(raw, StandardCharsets.UTF_8).trim();
                    if (raw.length <= 256 && token.matches("[A-Za-z0-9_-]{32,128}")) return "Bearer " + token;
                }
            }
        } catch (IOException | IllegalArgumentException ignored) {
            // Never include credential contents in a probe startup error.
        }
        throw new IllegalArgumentException("invalid collector token file");
    }

    private static double d(Properties p, String k, double def) {
        try {
            return Double.parseDouble(p.getProperty(k, String.valueOf(def)));
        } catch (NumberFormatException e) {
            return def;
        }
    }

    private static int i(Properties p, String k, int def) {
        try {
            return Integer.parseInt(p.getProperty(k, String.valueOf(def)));
        } catch (NumberFormatException e) {
            return def;
        }
    }

    public String service() {
        return service;
    }

    public String environment() {
        return environment;
    }

    public String collectorUrl() {
        return collectorUrl;
    }

    public String collectorAuthorization() {
        return collectorAuthorization;
    }

    public double samplingRate() {
        return samplingRate;
    }

    public int slowThresholdMs() {
        return slowThresholdMs;
    }

    public int metricIntervalMs() {
        return metricIntervalMs;
    }

    public int flushIntervalMs() {
        return flushIntervalMs;
    }

    public int batchSize() {
        return batchSize;
    }

    public int queueCapacity() {
        return queueCapacity;
    }

    public boolean captureExceptionMessages() {
        return Boolean.parseBoolean(props.getProperty("error.capture.messages", "true"));
    }

    public boolean logCorrelationEnabled() {
        return Boolean.parseBoolean(props.getProperty("log.correlation.enabled", "false"));
    }

    public String logLevel() {
        return logLevel;
    }

    /** 增强后字节码的落盘目录（相对 agent 目录），空表示不落盘。 */
    public String dumpDir() {
        return dumpDir;
    }

    /** 埋点开关，如 pointcut.http-server=false。 */
    public boolean pointcutEnabled(String configKey) {
        return Boolean.parseBoolean(props.getProperty(configKey, "true"));
    }
}
