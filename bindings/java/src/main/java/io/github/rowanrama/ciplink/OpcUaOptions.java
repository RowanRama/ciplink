package io.github.rowanrama.ciplink;

import java.time.Duration;

/**
 * Options of {@link OpcUaDriver}. {@link #socketTimeout} is ignored ({@link #timeout} is the request timeout), and so
 * is {@link #hexDump} (the OPC UA library does not expose its frames).
 */
public final class OpcUaOptions extends DriverOptions<OpcUaOptions> {
    /** Default options. */
    public OpcUaOptions() {
    }

    /** The timeout of each request, and of connecting. Default 10 s. */
    public OpcUaOptions timeout(Duration timeout) {
        return put("timeout", seconds(timeout));
    }

    /** "None" (the default), "Basic256Sha256", "Aes128_Sha256_RsaOaep" or "Aes256_Sha256_RsaPss". */
    public OpcUaOptions securityPolicy(String policy) {
        return put("security_policy", policy);
    }

    /** "None" (the default), "Sign" or "SignAndEncrypt". */
    public OpcUaOptions securityMode(String mode) {
        return put("security_mode", mode);
    }

    /** A username/password identity; anonymous without one (the default). */
    public OpcUaOptions user(String username, String password) {
        put("username", username);
        return put("password", password);
    }

    /**
     * The client certificate (DER or PEM) and its private key (PEM), absolute or relative to {@link #pkiDir};
     * without them a self-signed certificate is made there on first use (with a security policy other than None).
     */
    public OpcUaOptions certificate(String certificatePath, String privateKeyPath) {
        put("certificate_path", certificatePath);
        return put("private_key_path", privateKeyPath);
    }

    /**
     * The PKI directory (own certificate, trusted and rejected server certificates); by default per user:
     * "ciplink/opcua-pki" in %LOCALAPPDATA% on Windows, else in $XDG_DATA_HOME (or ~/.local/share).
     */
    public OpcUaOptions pkiDir(String dir) {
        return put("pki_dir", dir);
    }

    /**
     * Development only: accept any server certificate unchecked. False (the default) requires it in pkiDir/trusted
     * and valid; an unknown one is refused and kept in pkiDir/rejected, from where moving it to trusted trusts it.
     */
    public OpcUaOptions trustServerCerts(boolean trust) {
        return put("trust_server_certs", trust);
    }
}
