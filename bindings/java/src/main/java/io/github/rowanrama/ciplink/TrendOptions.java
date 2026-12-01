package io.github.rowanrama.ciplink;

import java.time.Duration;
import java.util.LinkedHashMap;
import java.util.Map;

/** Options of {@link LogixDriver#trend(java.util.List, TrendOptions)}. */
public final class TrendOptions {
    private final Map<String, Object> json = new LinkedHashMap<>();

    /** Default options. */
    public TrendOptions() {
    }

    /** Sample period in milliseconds (whole microseconds); controllers accept 1 ms or more. Default 10. */
    public TrendOptions periodMs(double periodMs) {
        json.put("period_ms", periodMs);
        return this;
    }

    /** Samples kept until {@link Trend#read()}; when full the oldest are dropped. Default 4096. */
    public TrendOptions capacity(int samples) {
        json.put("capacity", samples);
        return this;
    }

    /** Stop sampling after this long; null runs until the trend is closed (the default). */
    public TrendOptions duration(Duration duration) {
        json.put("duration", DriverOptions.seconds(duration));
        return this;
    }

    String toJson() {
        return Json.write(json);
    }
}
