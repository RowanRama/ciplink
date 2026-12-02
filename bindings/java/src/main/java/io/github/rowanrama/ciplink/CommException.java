package io.github.rowanrama.ciplink;

/**
 * A connection failure ({@link Status#COMM}): refused, lost, timed out, the request queue full, a request past its
 * deadline, made while reconnecting or after close. {@link Status#CANCELLED} (a queued request cancelled) and
 * {@link Status#TIMEOUT} (a wait timed out) are comm failures too.
 */
public class CommException extends CiplinkException {
    private static final long serialVersionUID = 1L;

    /** Creates the exception. */
    public CommException(Status status, String message) {
        super(status, message);
    }
}
