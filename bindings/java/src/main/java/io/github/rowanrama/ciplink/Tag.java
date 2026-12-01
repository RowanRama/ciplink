package io.github.rowanrama.ciplink;

import java.util.ArrayList;
import java.util.Arrays;
import java.util.Collections;
import java.util.List;
import java.util.Map;
import java.util.Objects;

/**
 * The result for one tag of a read or write (or one generic message). A failure here is data, not an exception:
 * check {@link #isOk()} or {@link #error()}.
 *
 * <p>Values are {@code null}, {@link Boolean}, {@link Long} ({@link java.math.BigInteger} above
 * {@code Long.MAX_VALUE}), {@link Double} for REAL and LREAL, {@link String}, {@code byte[]} for raw bytes, a
 * {@link List} for arrays and a {@link Map} (members in order) for structures.
 */
public final class Tag {
    private final String name;
    private final Object value;
    private final String dataType;
    private final TagError error;

    /** Creates a result. */
    public Tag(String name, Object value, String dataType, TagError error) {
        this.name = Objects.requireNonNull(name);
        this.value = value;
        this.dataType = dataType;
        this.error = error;
    }

    /** The tag as requested. */
    public String name() {
        return name;
    }

    /** The value; null when the tag failed. */
    public Object value() {
        return value;
    }

    /** The data type name, such as {@code DINT} or {@code AtomicUDT}; null when unknown. */
    public String dataType() {
        return dataType;
    }

    /** Why the tag failed, or null on success. */
    public TagError error() {
        return error;
    }

    /** True when the tag succeeded. */
    public boolean isOk() {
        return error == null;
    }

    /**
     * The value as a long (any number; a Boolean is 0 or 1).
     *
     * @throws IllegalStateException the tag failed or has no value
     */
    public long longValue() {
        Object v = required();
        return v instanceof Boolean ? ((Boolean) v ? 1 : 0) : ((Number) v).longValue();
    }

    /**
     * The value as a double (any number).
     *
     * @throws IllegalStateException the tag failed or has no value
     */
    public double doubleValue() {
        return ((Number) required()).doubleValue();
    }

    /**
     * The value as a boolean.
     *
     * @throws IllegalStateException the tag failed or has no value
     */
    public boolean booleanValue() {
        return (Boolean) required();
    }

    /**
     * The value as a string.
     *
     * @throws IllegalStateException the tag failed or has no value
     */
    public String stringValue() {
        return (String) required();
    }

    /**
     * The value as a list (an array tag).
     *
     * @throws IllegalStateException the tag failed or has no value
     */
    @SuppressWarnings("unchecked")
    public List<Object> listValue() {
        return (List<Object>) required();
    }

    /**
     * The value as a map of its members in order (a structure tag).
     *
     * @throws IllegalStateException the tag failed or has no value
     */
    @SuppressWarnings("unchecked")
    public Map<String, Object> mapValue() {
        return (Map<String, Object>) required();
    }

    private Object required() {
        if (error != null) {
            throw new IllegalStateException(name + " failed: " + error);
        }
        if (value == null) {
            throw new IllegalStateException(name + " has no value");
        }
        return value;
    }

    /** A tag result object of the native JSON. */
    static Tag fromJson(Object json) {
        Map<?, ?> m = (Map<?, ?>) json;
        Object tag = m.get("tag");
        Object type = m.get("type");
        Object error = m.get("error");
        return new Tag(tag == null ? "" : tag.toString(), m.get("value"), type instanceof String ? (String) type : null,
            error instanceof Map ? TagError.fromJson((Map<?, ?>) error) : null);
    }

    /** The tag results of a parsed native result array. */
    static List<Tag> listFromJson(Object parsed) {
        List<Tag> tags = new ArrayList<>();
        for (Object o : (List<?>) parsed) {
            tags.add(fromJson(o));
        }
        return Collections.unmodifiableList(tags);
    }

    /** The tag results of a native result array. */
    static List<Tag> listFromJson(String json) {
        return listFromJson(Json.parse(json));
    }

    /** The one tag result of a native result object (or the first of an array). */
    static Tag oneFromJson(String json) {
        Object parsed = Json.parse(json);
        return fromJson(parsed instanceof List ? ((List<?>) parsed).get(0) : parsed);
    }

    @Override
    public boolean equals(Object o) {
        if (!(o instanceof Tag)) {
            return false;
        }
        Tag t = (Tag) o;
        return name.equals(t.name) && Objects.deepEquals(value, t.value) && Objects.equals(dataType, t.dataType)
            && Objects.equals(error, t.error);
    }

    @Override
    public int hashCode() {
        return Objects.hash(name, value instanceof byte[] ? Arrays.hashCode((byte[]) value) : value, dataType, error);
    }

    @Override
    public String toString() {
        String v = value instanceof byte[] ? Arrays.toString((byte[]) value) : String.valueOf(value);
        return error == null ? name + " = " + v + " (" + dataType + ")" : name + ": " + error;
    }
}
