package mini.apm.agent.util;

/** 最小 JSON 写出工具（探针不引入序列化库）。 */
public final class Json {

    private Json() {
    }

    public static String str(String s) {
        if (s == null) {
            return "\"\"";
        }
        return append(new StringBuilder(s.length() + 8), s).toString();
    }

    public static StringBuilder append(StringBuilder b, String s) {
        b.append('"');
        for (int i = 0; i < s.length(); i++) {
            char c = s.charAt(i);
            switch (c) {
                case '"' -> b.append("\\\"");
                case '\\' -> b.append("\\\\");
                case '\n' -> b.append("\\n");
                case '\r' -> b.append("\\r");
                case '\t' -> b.append("\\t");
                default -> {
                    if (c < 0x20) {
                        b.append("\\u00").append(Character.forDigit(c >> 4, 16))
                                .append(Character.forDigit(c & 15, 16));
                    } else {
                        b.append(c);
                    }
                }
            }
        }
        return b.append('"');
    }

    // Match String.getBytes(UTF_8), including its one-byte replacement for
    // unpaired surrogates, without allocating a second copy to measure it.
    public static int utf8Size(CharSequence text, int start, int maxPayload) {
        int size = text.length() - start;
        for (int i = start; size <= maxPayload && i < text.length(); i++) {
            char c = text.charAt(i);
            if (c < 128) continue;
            if (c < 2048) size++;
            else if (!Character.isSurrogate(c)) size += 2;
            else if (Character.isHighSurrogate(c) && i + 1 < text.length()
                    && Character.isLowSurrogate(text.charAt(i + 1))) {
                i++;
                size += 2;
            }
        }
        return size;
    }

    public static String num(long v) {
        return Long.toString(v);
    }

    public static String num(double v) {
        if (Double.isNaN(v) || Double.isInfinite(v)) {
            return "0";
        }
        return String.valueOf(Math.round(v * 10.0) / 10.0);
    }
}
