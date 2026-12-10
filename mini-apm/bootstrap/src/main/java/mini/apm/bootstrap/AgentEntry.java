package mini.apm.bootstrap;

import java.lang.instrument.Instrumentation;
import java.lang.reflect.Method;
import java.net.URL;
import java.net.URLClassLoader;
import java.nio.file.DirectoryStream;
import java.nio.file.Files;
import java.nio.file.Path;
import java.nio.file.Paths;
import java.util.ArrayList;
import java.util.List;
import java.util.jar.JarFile;

/**
 * -javaagent 入口。只做三件事：挂 bridge 到 bootstrap 加载器、
 * 用独立的类加载器加载 agent-core、反射调起真正的 premain。
 * 探针失败不能拖累应用：所有异常都在这里吞掉，只打日志。
 */
public final class AgentEntry {

    private AgentEntry() {
    }

    public static void premain(String agentArgs, Instrumentation inst) {
        try {
            start(agentArgs, inst);
        } catch (Throwable t) {
            System.err.println("[mini-apm] bootstrap error: " + t);
        }
    }

    private static void start(String agentArgs, Instrumentation inst) throws Exception {
        Path self = Paths.get(AgentEntry.class.getProtectionDomain().getCodeSource().getLocation().toURI());
        Path agentDir = self.getParent();
        String service = firstToken(agentArgs);

        Path bridgeJar = agentDir.resolve("bridge.jar");
        if (Files.isRegularFile(bridgeJar)) {
            inst.appendToBootstrapClassLoaderSearch(new JarFile(bridgeJar.toFile()));
        } else {
            System.err.println("[mini-apm] bridge.jar missing: " + bridgeJar);
        }

        List<URL> urls = new ArrayList<>();
        addIfExists(urls, agentDir.resolve("agent-core.jar"));
        Path lib = agentDir.resolve("lib");
        if (Files.isDirectory(lib)) {
            try (DirectoryStream<Path> ds = Files.newDirectoryStream(lib, "*.jar")) {
                for (Path p : ds) {
                    addIfExists(urls, p);
                }
            }
        }
        if (urls.isEmpty()) {
            System.err.println("[mini-apm] no agent jars under " + agentDir + ", agent disabled");
            return;
        }

        // 父加载器取 platform：agent 看得见 JDK，看不见应用类，实现类隔离
        URLClassLoader agentCl = new URLClassLoader("mini-apm-agent",
                urls.toArray(new URL[0]), ClassLoader.getPlatformClassLoader());

        Thread t = new Thread(() -> invokeCore(service, inst, agentDir, agentCl), "mini-apm-bootstrap");
        t.setDaemon(true);
        t.start();
        t.join(10_000L);
    }

    private static void invokeCore(String service, Instrumentation inst, Path agentDir, URLClassLoader agentCl) {
        try {
            Class<?> core = Class.forName("mini.apm.agent.Agent", true, agentCl);
            Method m = core.getMethod("premain", String.class, Instrumentation.class, Path.class);
            m.invoke(null, service, inst, agentDir);
        } catch (Throwable t) {
            System.err.println("[mini-apm] agent core start error: " + t);
        }
    }

    private static String firstToken(String s) {
        if (s == null || s.isBlank()) {
            return null;
        }
        return s.split(",")[0].trim();
    }

    private static void addIfExists(List<URL> list, Path p) {
        if (Files.isRegularFile(p)) {
            try {
                list.add(p.toUri().toURL());
            } catch (Exception ignored) {
            }
        }
    }
}
