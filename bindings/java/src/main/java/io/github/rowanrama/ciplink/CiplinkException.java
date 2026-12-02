package io.github.rowanrama.ciplink;

/**
 * A whole call failed. Per-tag failures are not thrown: they are a {@link Tag}'s {@link Tag#error()}.
 *
 * <p>The subclass says what kind of failure it was, and {@link #status()} gives the same as a {@link Status}:
 * {@link CommException} (connection, including queue full, deadline, reconnecting and cancelled),
 * {@link DataException}, {@link ResponseException}, {@link RequestException}, {@link InvalidArgumentException} and
 * {@link UnsupportedException}; a library bug ({@link Status#PANIC}) is a plain {@code CiplinkException}.
 */
public class CiplinkException extends RuntimeException {
    private static final long serialVersionUID = 1L;

    private final Status status;

    /** Creates the exception. */
    public CiplinkException(Status status, String message) {
        super(message);
        this.status = status;
    }

    /** The native status: the kind of failure. */
    public Status status() {
        return status;
    }

    /** The exception class of a native status code. */
    static CiplinkException of(int code, String message) {
        Status status = Status.of(code);
        switch (status) {
            case COMM:
            case TIMEOUT:
            case CANCELLED:
                return new CommException(status, message);
            case DATA:
                return new DataException(message);
            case RESPONSE:
                return new ResponseException(message);
            case REQUEST:
                return new RequestException(message);
            case INVALID_ARGUMENT:
                return new InvalidArgumentException(message);
            case UNSUPPORTED:
                return new UnsupportedException(message);
            default:
                return new CiplinkException(status, message);
        }
    }
}
