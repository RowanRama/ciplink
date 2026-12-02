package io.github.rowanrama.ciplink;

import java.util.Map;
import java.util.Objects;

/** Why one tag of a read or write failed: a failure on one tag is data, not an exception. */
public final class TagError {
    private final String message;
    private final ErrorKind kind;
    private final Integer status;
    private final Integer extendedStatus;
    private final CommKind commKind;

    /** Creates an error. */
    public TagError(String message, ErrorKind kind, Integer status, Integer extendedStatus, CommKind commKind) {
        this.message = Objects.requireNonNull(message);
        this.kind = Objects.requireNonNull(kind);
        this.status = status;
        this.extendedStatus = extendedStatus;
        this.commKind = commKind;
    }

    static TagError fromJson(Map<?, ?> e) {
        Object message = e.get("message");
        return new TagError(message == null ? "" : message.toString(), ErrorKind.fromName((String) e.get("kind")),
            integer(e.get("status")), integer(e.get("ext")), CommKind.fromName((String) e.get("comm")));
    }

    private static Integer integer(Object o) {
        return o instanceof Number ? ((Number) o).intValue() : null;
    }

    /** The error message. */
    public String message() {
        return message;
    }

    /** The class of the failure. */
    public ErrorKind kind() {
        return kind;
    }

    /** The CIP general status (or the protocol's status code) of the failure, null when there is none. */
    public Integer status() {
        return status;
    }

    /** The CIP extended status of the failure, null when there is none. */
    public Integer extendedStatus() {
        return extendedStatus;
    }

    /** The kind of a communication failure ({@link ErrorKind#COMM}) when it is known, else null. */
    public CommKind commKind() {
        return commKind;
    }

    @Override
    public boolean equals(Object o) {
        if (!(o instanceof TagError)) {
            return false;
        }
        TagError t = (TagError) o;
        return message.equals(t.message) && kind == t.kind && Objects.equals(status, t.status)
            && Objects.equals(extendedStatus, t.extendedStatus) && commKind == t.commKind;
    }

    @Override
    public int hashCode() {
        return Objects.hash(message, kind, status, extendedStatus, commKind);
    }

    @Override
    public String toString() {
        return kind.nativeName() + (commKind != null ? "/" + commKind.nativeName() : "") + ": " + message;
    }
}
