package mini.apm.bridge;

/**
 * 挂在 bootstrap 加载器上的桥。被增强的 JDK 类由 bootstrap 定义，
 * 它们只能看见这个类；真正的实现在 agent-core 里通过 init 注入。
 *
 * 两条硬规则（对齐设计文档 5.2）：
 *  1. 未初始化或内部抛异常时静默返回，绝不影响宿主；
 *  2. span 为 null 时直接返回（探针不可用时的降级路径）。
 */
public final class Bridge {

    public interface Impl {
        Object enter(String type, Object target, Object[] args);

        void exit(Object span, Object result);

        void exitWithError(Object span, Throwable t);
    }

    private static volatile Impl impl;

    private Bridge() {
    }

    public static void init(Impl i) {
        impl = i;
    }

    public static Object enter(String type, Object target, Object[] args) {
        Impl i = impl;
        if (i == null) {
            return null;
        }
        try {
            return i.enter(type, target, args);
        } catch (Throwable t) {
            return null;
        }
    }

    public static void exit(Object span, Object result) {
        Impl i = impl;
        if (i == null || span == null) {
            return;
        }
        try {
            i.exit(span, result);
        } catch (Throwable ignored) {
        }
    }

    public static void exitWithError(Object span, Throwable t) {
        Impl i = impl;
        if (i == null || span == null) {
            return;
        }
        try {
            i.exitWithError(span, t);
        } catch (Throwable ignored) {
        }
    }
}
