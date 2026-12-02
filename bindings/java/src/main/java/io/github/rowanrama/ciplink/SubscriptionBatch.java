package io.github.rowanrama.ciplink;

import java.util.List;
import java.util.Map;

/** One batch of changes of a subscription. */
public final class SubscriptionBatch {
    private final List<Tag> tags;
    private final long dropped;

    SubscriptionBatch(List<Tag> tags, long dropped) {
        this.tags = tags;
        this.dropped = dropped;
    }

    /** The batch of the native JSON {@code {"results": [...], "dropped": n}}. */
    static SubscriptionBatch parse(String json) {
        Map<?, ?> m = (Map<?, ?>) Json.parse(json);
        Object dropped = m.get("dropped");
        return new SubscriptionBatch(Tag.listFromJson(m.get("results")),
            dropped instanceof Number ? ((Number) dropped).longValue() : 0);
    }

    /** The tags that changed since the previous batch, in subscription order (every tag the first time). */
    public List<Tag> tags() {
        return tags;
    }

    /**
     * Changes dropped since the previous batch: a tag changed again before its change was taken, so only its latest
     * result is in {@link #tags()}.
     */
    public long dropped() {
        return dropped;
    }

    @Override
    public String toString() {
        return tags + (dropped > 0 ? " (" + dropped + " dropped)" : "");
    }
}
