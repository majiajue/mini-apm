package mini.apm.agent.instrument;

import java.lang.instrument.ClassFileTransformer;
import java.security.ProtectionDomain;
import java.util.List;
import java.util.function.Predicate;

/** 类加载期 transformer：命中的类交给 Weaver 织入，任何失败都返回原字节码。 */
public final class Transformer implements ClassFileTransformer {

    private final Predicate<String> pointcutEnabled;
    private final java.nio.file.Path dumpDir;

    public Transformer(Predicate<String> pointcutEnabled, java.nio.file.Path dumpDir) {
        this.pointcutEnabled = pointcutEnabled;
        this.dumpDir = dumpDir;
    }

    @Override
    public byte[] transform(ClassLoader loader, String className, Class<?> beingRedefined,
                            ProtectionDomain protectionDomain, byte[] classfileBuffer) {
        if (classfileBuffer == null || className == null) {
            return null;
        }
        try {
            List<Pointcut> hits = Pointcuts.forClass(className, pointcutEnabled);
            if (hits.isEmpty()) {
                return null;
            }
            return Weaver.transform(classfileBuffer, hits, dumpDir, loader);
        } catch (Throwable t) {
            mini.apm.agent.SimpleLog.debug("transform " + className + " failed: " + t);
            return null;
        }
    }
}
