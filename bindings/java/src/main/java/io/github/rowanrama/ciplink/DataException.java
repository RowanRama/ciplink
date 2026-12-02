package io.github.rowanrama.ciplink;

/** A value could not be encoded or a reply could not be decoded ({@link Status#DATA}). */
public class DataException extends CiplinkException {
    private static final long serialVersionUID = 1L;

    /** Creates the exception. */
    public DataException(String message) {
        super(Status.DATA, message);
    }
}
