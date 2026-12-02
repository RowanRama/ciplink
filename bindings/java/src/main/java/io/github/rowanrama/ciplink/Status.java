package io.github.rowanrama.ciplink;

/** The status of a failed call ({@code CiplinkStatus} in ciplink.h): the kind of a {@link CiplinkException}. */
public enum Status {
    /** Success. */
    OK,
    /** Connection or socket failure: {@link CommException}. */
    COMM,
    /** A value that cannot be encoded or a reply that cannot be decoded: {@link DataException}. */
    DATA,
    /** The device returned an error reply: {@link ResponseException}. */
    RESPONSE,
    /** The request could not be built from the input: {@link RequestException}. */
    REQUEST,
    /** A bad argument, such as malformed options: {@link InvalidArgumentException}. */
    INVALID_ARGUMENT,
    /** The driver kind does not support the call: {@link UnsupportedException}. */
    UNSUPPORTED,
    /** An internal error in the native library (a bug); the driver stays usable. */
    PANIC,
    /** A wait timed out; the request carries on: {@link CommException}. */
    TIMEOUT,
    /** The request was cancelled while it was queued, and never sent: {@link CommException}. */
    CANCELLED;

    /** The status of a native status code ({@link #PANIC} for an unknown one). */
    static Status of(int code) {
        Status[] all = values();
        return code >= 0 && code < all.length ? all[code] : PANIC;
    }
}
