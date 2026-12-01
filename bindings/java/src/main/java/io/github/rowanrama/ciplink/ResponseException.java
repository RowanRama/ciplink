package io.github.rowanrama.ciplink;

/** The device returned an error reply (a Modbus exception, a refused service) ({@link Status#RESPONSE}). */
public class ResponseException extends CiplinkException {
    private static final long serialVersionUID = 1L;

    /** Creates the exception. */
    public ResponseException(String message) {
        super(Status.RESPONSE, message);
    }
}
