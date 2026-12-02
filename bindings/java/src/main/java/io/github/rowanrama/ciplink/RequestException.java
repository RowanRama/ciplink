package io.github.rowanrama.ciplink;

/** The request could not be built from the input (an unknown tag, bad credentials, an option out of range) ({@link Status#REQUEST}). */
public class RequestException extends CiplinkException {
    private static final long serialVersionUID = 1L;

    /** Creates the exception. */
    public RequestException(String message) {
        super(Status.REQUEST, message);
    }
}
