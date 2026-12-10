package mini.apm.agent;

import mini.apm.agent.util.Ids;
import mini.apm.agent.util.Json;

import java.lang.management.ManagementFactory;
import java.lang.management.RuntimeMXBean;
import java.util.ArrayList;
import java.util.List;

import static mini.apm.agent.util.Json.str;

/** 进程注册信息（对齐设计文档 5.5：JVM 参数做掩码，不上报系统属性和环境变量）。 */
final class ProcessInfo {

    private ProcessInfo() {
    }

    static String buildJson(AgentConfig cfg) {
        RuntimeMXBean rt = ManagementFactory.getRuntimeMXBean();
        StringBuilder b = new StringBuilder(512);
        b.append('{');
        b.append("\"service\":").append(str(cfg.service())).append(',');
        b.append("\"instance\":").append(str(Ids.INSTANCE)).append(',');
        b.append("\"language\":\"java\",");
        b.append("\"pid\":").append(ProcessHandle.current().pid()).append(',');
        b.append("\"host\":").append(str(Ids.hostname())).append(',');
        b.append("\"user\":").append(str(System.getProperty("user.name", ""))).append(',');
        b.append("\"runtime\":").append(str("java " + System.getProperty("java.version")
                + " (" + System.getProperty("java.vm.name", "?") + ")")).append(',');
        b.append("\"maxHeapBytes\":").append(Runtime.getRuntime().maxMemory()).append(',');
        b.append("\"agentVersion\":\"0.1.0\",");
        b.append("\"startedAt\":").append(System.currentTimeMillis()).append(',');
        b.append("\"environment\":").append(str(cfg.environment())).append(',');
        b.append("\"vmOptions\":").append(str(maskedVmOptions(rt)));
        b.append('}');
        return b.toString();
    }

    private static String maskedVmOptions(RuntimeMXBean rt) {
        List<String> masked = new ArrayList<>();
        for (String arg : rt.getInputArguments()) {
            int eq = arg.indexOf('=');
            if (eq > 0) {
                String key = arg.substring(0, eq).toLowerCase();
                if (key.contains("password") || key.contains("secret")
                        || key.contains("token") || key.contains("key")) {
                    masked.add(arg.substring(0, eq) + "=***");
                    continue;
                }
            }
            masked.add(arg);
        }
        return String.join(" ", masked);
    }
}
