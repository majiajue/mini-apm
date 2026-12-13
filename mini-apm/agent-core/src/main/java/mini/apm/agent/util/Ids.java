package mini.apm.agent.util;

import java.net.InetAddress;
import java.util.HexFormat;
import java.util.concurrent.ThreadLocalRandom;

/** 标识与随机 ID。 */
public final class Ids {

    private static final HexFormat HEX = HexFormat.of();
    private static final String HOSTNAME = resolveHostname();

    public static final String INSTANCE = HOSTNAME + "-" + ProcessHandle.current().pid();

    private Ids() {
    }

    public static String hostname() {
        return HOSTNAME;
    }

    /** 32 位十六进制 traceId。 */
    public static String traceId() {
        return spanId() + spanId();
    }

    /** 16 位十六进制 spanId。 */
    public static String spanId() {
        return HEX.toHexDigits(ThreadLocalRandom.current().nextLong());
    }

    private static String resolveHostname() {
        try {
            return InetAddress.getLocalHost().getHostName();
        } catch (Exception e) {
            return "unknown";
        }
    }
}
