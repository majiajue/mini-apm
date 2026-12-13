package mini.apm.agent.instrument;

import org.objectweb.asm.ClassReader;
import org.objectweb.asm.ClassVisitor;
import org.objectweb.asm.ClassWriter;
import org.objectweb.asm.Label;
import org.objectweb.asm.MethodVisitor;
import org.objectweb.asm.Opcodes;
import org.objectweb.asm.Type;

import java.io.IOException;
import java.lang.reflect.Modifier;
import java.nio.file.Files;
import java.nio.file.Path;
import java.util.ArrayList;
import java.util.List;

/**
 * 织入器（M3 核心）。做法：原方法改名为 {@code name$mini$orig} 原样保留，
 * 在原名上生成 wrapper：
 *
 *   Object h = Bridge.enter(type, this, args);
 *   try { r = this.name$mini$orig(args); Bridge.exit(h, r); return r; }
 *   catch (Throwable t) { Bridge.exitWithError(h, t); throw t; }
 *
 * 优点：不需要 AdviceAdapter（asm-commons 本地仓库没有）；
 * 限制：新增了方法，只能用于类加载期 transform，不能用于 retransform。
 * 探针在 premain 注册 transformer，先于业务类加载，满足当前场景。
 */
public final class Weaver implements Opcodes {

    private static final String BRIDGE = "mini/apm/bridge/Bridge";
    private static final String ENTER_DESC =
            "(Ljava/lang/String;Ljava/lang/Object;[Ljava/lang/Object;)Ljava/lang/Object;";
    private static final String EXIT_DESC = "(Ljava/lang/Object;Ljava/lang/Object;)V";
    private static final String EXIT_ERR_DESC = "(Ljava/lang/Object;Ljava/lang/Throwable;)V";
    private static final String ORIG_SUFFIX = "$mini$orig";

    private record MethodInfo(int access, String name, String desc, String[] exceptions) {
    }

    private Weaver() {
    }

    /** 命中埋点则返回增强后的字节码，否则返回 null。loader 为被转换类的定义加载器。 */
    public static byte[] transform(byte[] classBytes, List<Pointcut> pointcuts, Path dumpDir,
                                   ClassLoader loader) {
        ClassReader cr = new ClassReader(classBytes);
        List<Pointcut> hits = pointcuts.stream()
                .filter(p -> p.className().equals(cr.getClassName()))
                .toList();
        if (hits.isEmpty()) {
            return null;
        }

        // 第一遍：找匹配的方法（只用头部信息，跳过代码与帧）
        List<MethodInfo> matched = new ArrayList<>();
        boolean[] isInterface = {false};
        cr.accept(new ClassVisitor(Opcodes.ASM9) {
            @Override
            public void visit(int version, int access, String name, String sig, String superName, String[] ifaces) {
                isInterface[0] = (access & ACC_INTERFACE) != 0;
            }

            @Override
            public MethodVisitor visitMethod(int access, String name, String desc, String sig, String[] ex) {
                if ((access & (ACC_ABSTRACT | ACC_NATIVE)) == 0
                        && hits.stream().anyMatch(p -> p.methodName().equals(name)
                        && p.methodDesc().equals(desc))) {
                    matched.add(new MethodInfo(access, name, desc, ex));
                }
                return null; // 第一遍不需要方法体
            }
        }, ClassReader.SKIP_CODE);

        if (isInterface[0] || matched.isEmpty()) {
            return null;
        }

        // 第二遍：原方法改名复制 + 在原名上生成 wrapper
        ClassWriter cw = new ClassWriter(ClassWriter.COMPUTE_FRAMES | ClassWriter.COMPUTE_MAXS) {
            @Override
            protected String getCommonSuperClass(String t1, String t2) {
                return commonSuper(t1, t2, loader);
            }
        };
        cr.accept(new ClassVisitor(Opcodes.ASM9, cw) {
            @Override
            public MethodVisitor visitMethod(int access, String name, String desc, String sig, String[] ex) {
                MethodInfo info = matched.stream()
                        .filter(m -> m.name().equals(name) && m.desc().equals(desc))
                        .findFirst().orElse(null);
                if (info == null) {
                    return super.visitMethod(access, name, desc, sig, ex);
                }
                String type = hits.stream()
                        .filter(p -> p.methodName().equals(name) && p.methodDesc().equals(desc))
                        .findFirst().orElseThrow().type();
                emitWrapper(cw, cr.getClassName(), type, info);
                // 原方法体原样复制，仅改名
                return super.visitMethod(access, info.name() + ORIG_SUFFIX, info.desc(), null, info.exceptions());
            }
        }, ClassReader.SKIP_FRAMES);

        byte[] out = cw.toByteArray();
        dump(dumpDir, cr.getClassName(), out);
        return out;
    }

    private static void emitWrapper(ClassWriter cw, String owner, String type, MethodInfo m) {
        MethodVisitor mv = cw.visitMethod(m.access(), m.name(), m.desc(), null, m.exceptions());
        boolean isStatic = Modifier.isStatic(m.access());
        Type[] args = Type.getArgumentTypes(m.desc());
        Type ret = Type.getReturnType(m.desc());

        int argSlots = 0;
        for (Type a : args) {
            argSlots += a.getSize();
        }
        int base = (isStatic ? 0 : 1) + argSlots;
        int h = base;     // Bridge 句柄
        int r = base + 1; // 返回值暂存（long/double 占 r、r+1 两槽，无冲突）

        mv.visitCode();

        // ---- Bridge.enter(type, this|null, args|null) ----
        mv.visitLdcInsn(type);
        if (isStatic) {
            mv.visitInsn(ACONST_NULL);
        } else {
            mv.visitVarInsn(ALOAD, 0);
        }
        // Hikari only needs the pool object. Skip boxing the timeout on every borrow.
        if (args.length == 0 || "hikari".equals(type)) {
            mv.visitInsn(ACONST_NULL);
        } else {
            pushInt(mv, args.length);
            mv.visitTypeInsn(ANEWARRAY, "java/lang/Object");
            int slot = isStatic ? 0 : 1;
            for (int i = 0; i < args.length; i++) {
                mv.visitInsn(DUP);            // [arr, arr]
                load(mv, slot, args[i]);      // [arr, arr, v]
                box(mv, args[i]);             // [arr, arr, v*]
                pushInt(mv, i);               // [arr, arr, v*, i]
                mv.visitInsn(SWAP);           // [arr, arr, i, v*]
                mv.visitInsn(AASTORE);        // [arr]
                slot += args[i].getSize();
            }
        }
        mv.visitMethodInsn(INVOKESTATIC, BRIDGE, "enter", ENTER_DESC, false);
        mv.visitVarInsn(ASTORE, h);

        Label start = new Label();
        Label end = new Label();
        Label handler = new Label();
        mv.visitTryCatchBlock(start, end, handler, "java/lang/Throwable");
        mv.visitLabel(start);

        // ---- 调用改名后的原方法 ----
        if (!isStatic) {
            mv.visitVarInsn(ALOAD, 0);
        }
        int slot = isStatic ? 0 : 1;
        for (Type a : args) {
            load(mv, slot, a);
            slot += a.getSize();
        }
        mv.visitMethodInsn(isStatic ? INVOKESTATIC : INVOKEVIRTUAL, owner,
                m.name() + ORIG_SUFFIX, m.desc(), false);

        // ---- Bridge.exit(h, result) + return（结果经局部变量 r 中转）----
        switch (ret.getSort()) {
            case Type.VOID -> {
                mv.visitVarInsn(ALOAD, h);
                mv.visitInsn(ACONST_NULL);
                mv.visitMethodInsn(INVOKESTATIC, BRIDGE, "exit", EXIT_DESC, false);
                mv.visitLabel(end);
                mv.visitInsn(RETURN);
            }
            case Type.OBJECT, Type.ARRAY -> {
                mv.visitVarInsn(ASTORE, r);
                mv.visitVarInsn(ALOAD, h);
                mv.visitVarInsn(ALOAD, r);
                mv.visitMethodInsn(INVOKESTATIC, BRIDGE, "exit", EXIT_DESC, false);
                mv.visitLabel(end);
                mv.visitVarInsn(ALOAD, r);
                mv.visitInsn(ARETURN);
            }
            case Type.INT, Type.BYTE, Type.SHORT, Type.CHAR -> {
                mv.visitVarInsn(ISTORE, r);
                mv.visitVarInsn(ALOAD, h);
                mv.visitVarInsn(ILOAD, r);
                mv.visitMethodInsn(INVOKESTATIC, "java/lang/Integer", "valueOf", "(I)Ljava/lang/Integer;", false);
                mv.visitMethodInsn(INVOKESTATIC, BRIDGE, "exit", EXIT_DESC, false);
                mv.visitLabel(end);
                mv.visitVarInsn(ILOAD, r);
                mv.visitInsn(IRETURN);
            }
            case Type.BOOLEAN -> {
                mv.visitVarInsn(ISTORE, r);
                mv.visitVarInsn(ALOAD, h);
                mv.visitVarInsn(ILOAD, r);
                mv.visitMethodInsn(INVOKESTATIC, "java/lang/Boolean", "valueOf", "(Z)Ljava/lang/Boolean;", false);
                mv.visitMethodInsn(INVOKESTATIC, BRIDGE, "exit", EXIT_DESC, false);
                mv.visitLabel(end);
                mv.visitVarInsn(ILOAD, r);
                mv.visitInsn(IRETURN);
            }
            case Type.LONG -> {
                mv.visitVarInsn(LSTORE, r);
                mv.visitVarInsn(ALOAD, h);
                mv.visitVarInsn(LLOAD, r);
                mv.visitMethodInsn(INVOKESTATIC, "java/lang/Long", "valueOf", "(J)Ljava/lang/Long;", false);
                mv.visitMethodInsn(INVOKESTATIC, BRIDGE, "exit", EXIT_DESC, false);
                mv.visitLabel(end);
                mv.visitVarInsn(LLOAD, r);
                mv.visitInsn(LRETURN);
            }
            case Type.FLOAT -> {
                mv.visitVarInsn(FSTORE, r);
                mv.visitVarInsn(ALOAD, h);
                mv.visitVarInsn(FLOAD, r);
                mv.visitMethodInsn(INVOKESTATIC, "java/lang/Float", "valueOf", "(F)Ljava/lang/Float;", false);
                mv.visitMethodInsn(INVOKESTATIC, BRIDGE, "exit", EXIT_DESC, false);
                mv.visitLabel(end);
                mv.visitVarInsn(FLOAD, r);
                mv.visitInsn(FRETURN);
            }
            case Type.DOUBLE -> {
                mv.visitVarInsn(DSTORE, r);
                mv.visitVarInsn(ALOAD, h);
                mv.visitVarInsn(DLOAD, r);
                mv.visitMethodInsn(INVOKESTATIC, "java/lang/Double", "valueOf", "(D)Ljava/lang/Double;", false);
                mv.visitMethodInsn(INVOKESTATIC, BRIDGE, "exit", EXIT_DESC, false);
                mv.visitLabel(end);
                mv.visitVarInsn(DLOAD, r);
                mv.visitInsn(DRETURN);
            }
            default -> throw new UnsupportedOperationException("return sort " + ret.getSort());
        }

        // ---- catch: Bridge.exitWithError(h, t); throw t ----
        mv.visitLabel(handler);
        mv.visitInsn(DUP);                       // [t] -> [t, t]
        mv.visitVarInsn(ALOAD, h);               // [t, t, h]
        mv.visitInsn(SWAP);                      // [t, h, t]
        mv.visitMethodInsn(INVOKESTATIC, BRIDGE, "exitWithError", EXIT_ERR_DESC, false); // [t]
        mv.visitInsn(ATHROW);

        mv.visitMaxs(0, 0);
        mv.visitEnd();
    }

    private static void load(MethodVisitor mv, int slot, Type t) {
        switch (t.getSort()) {
            case Type.BOOLEAN, Type.BYTE, Type.SHORT, Type.CHAR, Type.INT -> mv.visitVarInsn(ILOAD, slot);
            case Type.FLOAT -> mv.visitVarInsn(FLOAD, slot);
            case Type.LONG -> mv.visitVarInsn(LLOAD, slot);
            case Type.DOUBLE -> mv.visitVarInsn(DLOAD, slot);
            default -> mv.visitVarInsn(ALOAD, slot);
        }
    }

    private static void box(MethodVisitor mv, Type t) {
        switch (t.getSort()) {
            case Type.BOOLEAN -> mv.visitMethodInsn(INVOKESTATIC, "java/lang/Boolean",
                    "valueOf", "(Z)Ljava/lang/Boolean;", false);
            case Type.BYTE, Type.SHORT, Type.INT -> mv.visitMethodInsn(INVOKESTATIC, "java/lang/Integer",
                    "valueOf", "(I)Ljava/lang/Integer;", false);
            case Type.CHAR -> mv.visitMethodInsn(INVOKESTATIC, "java/lang/Character",
                    "valueOf", "(C)Ljava/lang/Character;", false);
            case Type.LONG -> mv.visitMethodInsn(INVOKESTATIC, "java/lang/Long",
                    "valueOf", "(J)Ljava/lang/Long;", false);
            case Type.FLOAT -> mv.visitMethodInsn(INVOKESTATIC, "java/lang/Float",
                    "valueOf", "(F)Ljava/lang/Float;", false);
            case Type.DOUBLE -> mv.visitMethodInsn(INVOKESTATIC, "java/lang/Double",
                    "valueOf", "(D)Ljava/lang/Double;", false);
            default -> {
            }
        }
    }

    private static void pushInt(MethodVisitor mv, int v) {
        if (v >= -1 && v <= 5) {
            mv.visitInsn(ICONST_0 + v);
        } else if (v >= Byte.MIN_VALUE && v <= Byte.MAX_VALUE) {
            mv.visitIntInsn(BIPUSH, v);
        } else {
            mv.visitIntInsn(SIPUSH, v);
        }
    }

    /**
     * 用被转换类的加载器解析类型层级，找真实公共父类型。
     * 无条件返回 Object 是错的：合并点后如果有针对具体类型的 invokevirtual，
     * 验证器会报 Bad type on operand stack（H2 的 org/h2/value/Value 就是这么炸的）。
     */
    static String commonSuper(String t1, String t2, ClassLoader loader) {
        if (t1.equals(t2)) {
            return t1;
        }
        Class<?> c1 = tryLoad(t1, loader);
        Class<?> c2 = tryLoad(t2, loader);
        if (c1 == null || c2 == null) {
            return "java/lang/Object";
        }
        java.util.Set<String> supers1 = new java.util.HashSet<>();
        collectSupers(c1, supers1);
        for (Class<?> k = c2; k != null; k = k.getSuperclass()) {
            if (supers1.contains(k.getName())) {
                return k.getName().replace('.', '/');
            }
        }
        java.util.Set<String> ifaces2 = new java.util.HashSet<>();
        collectSupers(c2, ifaces2);
        supers1.retainAll(ifaces2); // 公共接口（含 java/lang/Object 之外）
        if (!supers1.isEmpty()) {
            return supers1.iterator().next().replace('.', '/');
        }
        return "java/lang/Object";
    }

    private static void collectSupers(Class<?> c, java.util.Set<String> out) {
        for (Class<?> k = c; k != null; k = k.getSuperclass()) {
            out.add(k.getName());
            for (Class<?> i : k.getInterfaces()) {
                collectSupers(i, out);
            }
        }
    }

    private static Class<?> tryLoad(String internalName, ClassLoader loader) {
        String dotted = internalName.replace('/', '.');
        ClassLoader[] candidates = {
                loader, Weaver.class.getClassLoader(), ClassLoader.getPlatformClassLoader(), null};
        for (ClassLoader cl : candidates) {
            try {
                return Class.forName(dotted, false, cl);
            } catch (Throwable ignored) {
            }
        }
        return null;
    }

    private static void dump(Path dumpDir, String internalName, byte[] bytes) {
        if (dumpDir == null) {
            return;
        }
        try {
            Path p = dumpDir.resolve(internalName.replace('/', '_') + ".class");
            if (p.getParent() != null) {
                Files.createDirectories(p.getParent());
            }
            Files.write(p, bytes);
        } catch (IOException ignored) {
        }
    }
}
