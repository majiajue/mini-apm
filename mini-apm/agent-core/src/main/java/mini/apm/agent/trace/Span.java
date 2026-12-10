package mini.apm.agent.trace;

import java.util.ArrayList;
import java.util.List;
import java.util.Map;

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
    public final List<Span> children = new ArrayList<>();
    public final Map<String, Object> tags = new java.util.LinkedHashMap<>();
    public long durationMicros;
    public boolean error;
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
        if (v != null) {
            tags.put(k, v);
        }
    }
}
