package io.github.rowanrama.ciplink;

/**
 * A CIP generic message (explicit messaging, like a Logix MSG instruction), for
 * {@link AbstractCipDriver#genericMessage}. Setters chain:
 * {@code new CipMessage(0x0E, 1, 1).attribute(3).connected(false)}.
 */
public final class CipMessage {
    final int service;
    final int classCode;
    final int instance;
    Integer attribute;
    byte[] requestData = new byte[0];
    boolean connected = true;
    boolean unconnectedSend;
    String routePath;
    String name;

    /**
     * A message.
     *
     * @param service   the service code, such as 0x0E (Get Attribute Single)
     * @param classCode the class code
     * @param instance  the instance, 0 for the class attributes
     */
    public CipMessage(int service, int classCode, int instance) {
        this.service = service;
        this.classCode = classCode;
        this.instance = instance;
    }

    /** The attribute, or null for none (the default). */
    public CipMessage attribute(Integer attribute) {
        this.attribute = attribute;
        return this;
    }

    /** The request data (none by default). */
    public CipMessage requestData(byte[] data) {
        this.requestData = data == null ? new byte[0] : data.clone();
        return this;
    }

    /** Send over the CIP connection (a Forward Open first if needed; the default), else unconnected. */
    public CipMessage connected(boolean connected) {
        this.connected = connected;
        return this;
    }

    /** Unconnected only: wrap the request in an Unconnected Send along {@link #routePath}. Default false. */
    public CipMessage unconnectedSend(boolean unconnectedSend) {
        this.unconnectedSend = unconnectedSend;
        return this;
    }

    /** The route of the Unconnected Send: null for the driver's path (the default), "" for none, else e.g. "bp/2". */
    public CipMessage routePath(String routePath) {
        this.routePath = routePath;
        return this;
    }

    /** The name of the result ({@link Tag#name()}); "generic" by default. */
    public CipMessage name(String name) {
        this.name = name;
        return this;
    }
}
