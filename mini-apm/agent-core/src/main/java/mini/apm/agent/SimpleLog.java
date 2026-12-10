package mini.apm.agent;

import java.io.IOException;
import java.nio.charset.StandardCharsets;
import java.nio.file.Files;
import java.nio.file.Path;
import java.nio.file.StandardOpenOption;
import java.time.LocalDateTime;
import java.time.format.DateTimeFormatter;

/** 极简日志：stdout + agent 目录下 logs/agent.log。 */
public final class SimpleLog {

    private static final DateTimeFormatter TS = DateTimeFormatter.ISO_LOCAL_DATE_TIME;

    private static Path dir;
    private static boolean debug;

    private SimpleLog() {
    }

    public static void init(Path logDir, String level) {
        dir = logDir;
        debug = "debug".equalsIgnoreCase(level);
        try {
            Files.createDirectories(dir);
        } catch (IOException ignored) {
        }
    }

    public static void info(String msg) {
        log("INFO", msg);
    }

    public static void warn(String msg) {
        log("WARN", msg);
    }

    public static void error(String msg) {
        log("ERROR", msg);
    }

    public static void debug(String msg) {
        if (debug) {
            log("DEBUG", msg);
        }
    }

    private static synchronized void log(String level, String msg) {
        String line = "[" + TS.format(LocalDateTime.now()) + "] " + level + " " + msg;
        System.out.println(line);
        if (dir != null) {
            try {
                Files.write(dir.resolve("agent.log"),
                        (line + System.lineSeparator()).getBytes(StandardCharsets.UTF_8),
                        StandardOpenOption.CREATE, StandardOpenOption.APPEND);
            } catch (IOException ignored) {
            }
        }
    }
}
