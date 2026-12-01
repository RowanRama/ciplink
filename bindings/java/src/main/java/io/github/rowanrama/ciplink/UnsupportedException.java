package io.github.rowanrama.ciplink;

/** The driver kind does not support the call (a CIP call on a Modbus driver), or the native library has another ABI version ({@link Status#UNSUPPORTED}). */
public class UnsupportedException extends CiplinkException {
    private static final long serialVersionUID = 1L;

    /** Creates the exception. */
    public UnsupportedException(String message) {
        super(Status.UNSUPPORTED, message);
    }
}
