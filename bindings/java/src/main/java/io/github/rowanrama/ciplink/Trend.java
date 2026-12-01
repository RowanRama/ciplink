package io.github.rowanrama.ciplink;

import com.sun.jna.Pointer;
import java.time.Instant;
import java.time.temporal.ChronoUnit;
import java.util.ArrayList;
import java.util.Collections;
import java.util.List;
import java.util.Map;

/**
 * A running controller-side trend, from {@link LogixDriver#trend}: the controller samples the pens every period into
 * its trend buffer and a worker thread uploads them on a connection of its own. {@link #stop()} stops it and waits
 * for the cleanup; {@link #close()} stops it without waiting and frees it.
 */
public final class Trend implements AutoCloseable {
    /** A pen: the tag and the type sampled ("BOOL" for a bit or a BOOL array element). */
    public static final class Pen {
        private final String tag;
        private final String dataType;

        Pen(String tag, String dataType) {
            this.tag = tag;
            this.dataType = dataType;
        }

        /** The tag. */
        public String tag() {
            return tag;
        }

        /** The type sampled. */
        public String dataType() {
            return dataType;
        }

        @Override
        public String toString() {
            return tag + " (" + dataType + ")";
        }
    }

    /** One sample of every pen. */
    public static final class Sample {
        private final long timestampMicros;
        private final long elapsedMicros;
        private final List<Object> values;

        Sample(long timestampMicros, long elapsedMicros, List<Object> values) {
            this.timestampMicros = timestampMicros;
            this.elapsedMicros = elapsedMicros;
            this.values = values;
        }

        /** Controller time of the sample. */
        public Instant timestamp() {
            return Instant.EPOCH.plus(timestampMicros, ChronoUnit.MICROS);
        }

        /** Controller time of the sample, microseconds since 1970 UTC. */
        public long timestampMicros() {
            return timestampMicros;
        }

        /** Time since the trend started, microseconds. */
        public long elapsedMicros() {
            return elapsedMicros;
        }

        /** One value per pen, in pen order (the types of {@link Tag#value()}). */
        public List<Object> values() {
            return values;
        }
    }

    private final NativeHandle handle;
    private final List<Pen> pens;
    private final long startTimeMicros;

    Trend(Pointer pointer) {
        handle = new NativeHandle("trend", pointer, CiplinkLib.LIB::ciplink_trend_free, null);
        Map<?, ?> info = info();
        List<Pen> list = new ArrayList<>();
        for (Object o : (List<?>) info.get("pens")) {
            Map<?, ?> pen = (Map<?, ?>) o;
            list.add(new Pen((String) pen.get("tag"), (String) pen.get("type")));
        }
        pens = Collections.unmodifiableList(list);
        startTimeMicros = ((Number) info.get("start_time_us")).longValue();
    }

    private Map<?, ?> info() {
        return (Map<?, ?>) handle.json(CiplinkLib.LIB::ciplink_trend_info);
    }

    /** The pens, in the order of the sample values. */
    public List<Pen> pens() {
        return pens;
    }

    /** Controller time the trend started, microseconds since 1970 UTC. */
    public long startTimeMicros() {
        return startTimeMicros;
    }

    /** True until the trend is stopped, its duration is over, or it failed. */
    public boolean isRunning() {
        return Boolean.TRUE.equals(info().get("running"));
    }

    /** Samples uploaded so far, including dropped ones. */
    public long received() {
        return ((Number) info().get("received")).longValue();
    }

    /** Samples dropped because {@link TrendOptions#capacity} samples were waiting to be read. */
    public long dropped() {
        return ((Number) info().get("dropped")).longValue();
    }

    /** Why the trend failed, null if it has not. */
    public String error() {
        return (String) info().get("error");
    }

    /**
     * Takes the samples uploaded since the last read, oldest first.
     *
     * @throws CiplinkException the trend failed and no samples are left
     */
    public List<Sample> read() {
        List<Sample> samples = new ArrayList<>();
        for (Object o : (List<?>) handle.json(CiplinkLib.LIB::ciplink_trend_read)) {
            Map<?, ?> s = (Map<?, ?>) o;
            samples.add(new Sample(((Number) s.get("timestamp_us")).longValue(),
                ((Number) s.get("elapsed_us")).longValue(), Driver.asList(s.get("values"))));
        }
        return samples;
    }

    /**
     * Stops the trend and waits for its cleanup; the samples uploaded until then can still be read.
     *
     * @throws CiplinkException the trend failed
     */
    public void stop() {
        handle.check(CiplinkLib.LIB::ciplink_trend_close);
    }

    /** Stops the trend without waiting (the cleanup finishes in the background) and frees it. Idempotent. */
    @Override
    public void close() {
        handle.close();
    }
}
