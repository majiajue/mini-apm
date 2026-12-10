package mini.apm.agent.util;

import java.net.InetAddress;
import java.util.concurrent.ThreadLocalRandom;

/** 标识与随机 ID。 */
public final class Ids {

    private static final String HOSTNAME = resolveHostname();

    public static final String INSTANCE = HOSTNAME + "-" + ProcessHandle.current().pid();

    private Ids() {
    }

    public static String hostname() {
        return HOSTNAME;
    }

    /** 32 位十六进制 traceId。 */
    public static String traceId() {
        return String.format("%016x%016x",
                ThreadLocalRandom.current().nextLong(), ThreadLocalRandom.current().nextLong());
    }

    /** 16 位十六进制 spanId。 */
    public static String spanId() {
        return String.format("%016x", ThreadLocalRandom.current().nextLong());
    }

    private static String resolveHostname() {
        try {
            return InetAddress.getLocalHost().getHostName();
        } catch (Exception e) {
            return "unknown";
        }
    }
}
