package mini.apm.agent.trace;

import java.util.Arrays;

/** 一次方法调用的 span 数据（设计文档 5.4）。 */
public final class Span {

    public enum Kind {ENTRY, EXIT}

    public final String traceId;
    public final String spanId;
    public final String parentId;
    public final Kind kind;
    public final String component;
    public final String name;
    public final long startMicros;
    // Most spans have 2–4 tags. Keep key/value pairs inline in insertion order.
    Object[] tags = new Object[8];
    int tagSize;
    Span caller;
    public long durationMicros;
    public boolean error;
    int poolWaits;
    /** 埋点目标对象（request/response/连接等），只在本线程内短暂使用，不进 JSON。 */
    public transient Object target;
    transient Object tomcatRequest;

    public Span(String traceId, String spanId, String parentId, Kind kind,
                String component, String name, long startMicros) {
        this.traceId = traceId;
        this.spanId = spanId;
        this.parentId = parentId;
        this.kind = kind;
        this.component = component;
        this.name = name;
        this.startMicros = startMicros;
    }

    public void tag(String k, Object v) {
        if (v == null) return;
        for (int i = 0; i < tagSize; i += 2) {
            if (k.equals(tags[i])) {
                tags[i + 1] = v;
                return;
            }
        }
        if (tagSize == tags.length) tags = Arrays.copyOf(tags, tagSize * 2);
        tags[tagSize++] = k;
        tags[tagSize++] = v;
    }
}
