package io.github.rowanrama.ciplink;

import java.util.Locale;

/** The class of a per-tag failure ({@link TagError#kind()}). */
public enum ErrorKind {
    /** The tag, member or address does not exist. */
    NOT_FOUND,
    /** The value does not fit the tag's type. */
    BAD_VALUE,
    /** The request was malformed (a bad address, a bad NodeId). */
    BAD_REQUEST,
    /** The tag cannot be read or written (read-only, protected). */
    ACCESS,
    /** The device refused the request. */
    REFUSED,
    /** The controller's tag table changed (an online edit); the tag list was reloaded. */
    TABLE_CHANGED,
    /** A communication failure; {@link TagError#commKind()} says which. */
    COMM,
    /** The device reported an error of its own. */
    DEVICE,
    /** Anything else. */
    OTHER;

    /** The kind of a native name such as {@code "not_found"}, {@link #OTHER} if unknown. */
    public static ErrorKind fromName(String name) {
        if (name == null) {
            return OTHER;
        }
        try {
            return valueOf(name.toUpperCase(Locale.ROOT));
        } catch (IllegalArgumentException e) {
            return OTHER;
        }
    }

    /** The native name, such as {@code "not_found"}. */
    public String nativeName() {
        return name().toLowerCase(Locale.ROOT);
    }
}
