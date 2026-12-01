package io.github.rowanrama.ciplink;

/** A bad argument: malformed options, a bad path, or a call on a stopped adapter ({@link Status#INVALID_ARGUMENT}). */
public class InvalidArgumentException extends CiplinkException {
    private static final long serialVersionUID = 1L;

    /** Creates the exception. */
    public InvalidArgumentException(String message) {
        super(Status.INVALID_ARGUMENT, message);
    }
}
