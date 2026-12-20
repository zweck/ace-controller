package sh.ace.controller;

import java.io.Closeable;
import java.io.DataInputStream;
import java.io.DataOutputStream;
import java.io.IOException;
import java.net.InetAddress;
import java.net.InetSocketAddress;
import java.net.Socket;
import java.net.URI;
import java.nio.charset.StandardCharsets;
import java.security.GeneralSecurityException;
import java.security.MessageDigest;
import java.security.SecureRandom;
import java.security.cert.CertificateException;
import java.security.cert.X509Certificate;
import javax.net.ssl.SSLContext;
import javax.net.ssl.SSLHandshakeException;
import javax.net.ssl.SSLSocket;
import javax.net.ssl.TrustManager;
import javax.net.ssl.X509TrustManager;

/** A private trust domain for one paired computer. No global SSL overrides.
 * Kept independent of Android so the exact transport runs in the network tests.
 */
final class DirectTransport implements Closeable {
    private final SSLSocket socket;
    private final DataInputStream input;
    private final DataOutputStream output;

    static final class Denied extends IOException {}
    static final class IdentityChanged extends IOException {}

    static String deviceSecret() {
        byte[] bytes = new byte[32];
        new SecureRandom().nextBytes(bytes);
        return hex(bytes);
    }
    private static String hex(byte[] data) {
        StringBuilder s = new StringBuilder(data.length * 2);
        for (byte b : data) s.append(Character.forDigit((b & 255) >>> 4, 16)).append(Character.forDigit(b & 15, 16));
        return s.toString();
    }

    static URI address(String value) {
        URI uri = URI.create("tcp://" + value);
        if (uri.getHost() == null || uri.getUserInfo() != null || uri.getFragment() != null ||
            uri.getQuery() != null || !uri.getPath().isEmpty() || uri.getPort() < 1 || uri.getPort() > 65535)
            throw new IllegalArgumentException("Invalid host");
        return uri;
    }
    private static SSLContext context(String pin) throws GeneralSecurityException {
        if (!pin.matches("[0-9a-f]{64}")) throw new CertificateException("Missing host fingerprint");
        X509TrustManager trust = new X509TrustManager() {
            public X509Certificate[] getAcceptedIssuers() { return new X509Certificate[0]; }
            public void checkClientTrusted(X509Certificate[] chain, String type) throws CertificateException {
                throw new CertificateException("Server authentication only");
            }
            public void checkServerTrusted(X509Certificate[] chain, String type) throws CertificateException {
                if (chain == null || chain.length == 0) throw new CertificateException("Missing certificate");
                chain[0].checkValidity();
                try {
                    byte[] digest = MessageDigest.getInstance("SHA-256").digest(chain[0].getEncoded());
                    if (!pin.equals(hex(digest))) throw new CertificateException("Wrong host identity");
                } catch (GeneralSecurityException e) { throw new CertificateException(e); }
            }
        };
        SSLContext context = SSLContext.getInstance("TLS");
        context.init(null, new TrustManager[]{trust}, null);
        return context;
    }

    static DirectTransport connect(String address, String pin, String device, String invite)
            throws IOException, GeneralSecurityException {
        if (!device.matches("[0-9a-f]{64}") || (invite != null && !invite.matches("[0-9a-f]{48}")))
            throw new IllegalArgumentException("Invalid credentials");
        URI uri = address(address);
        SSLContext tls = context(pin);
        IOException last = new IOException("No route to host");
        for (InetAddress candidate : InetAddress.getAllByName(uri.getHost())) {
            SSLSocket socket = (SSLSocket)tls.getSocketFactory().createSocket();
            boolean accepted = false;
            try {
                socket.connect(new InetSocketAddress(candidate, uri.getPort()), 4500);
                socket.setSoTimeout(6500);
                socket.setTcpNoDelay(true);
                socket.startHandshake();
                DirectTransport session = new DirectTransport(socket);
                // Credentials are sent only after verifying the QR-pinned certificate.
                session.write("{\"v\":1,\"device\":\"" + device + "\"" +
                        (invite == null ? "" : ",\"invite\":\"" + invite + "\"") + "}");
                String reply = session.read();
                if ("{\"denied\":true}".equals(reply)) throw new Denied();
                if (!"{\"ready\":true}".equals(reply)) throw new IOException("Wrong protocol");
                socket.setSoTimeout(18000);
                accepted = true;
                return session;
            } catch (Denied e) { throw e; }
              catch (SSLHandshakeException e) {
                // Android can also report an interrupted network handover as
                // a handshake failure. Only trust failures require re-pairing.
                for (Throwable cause = e; cause != null; cause = cause.getCause())
                    if (cause instanceof CertificateException) throw new IdentityChanged();
                last = e;
              }
              catch (IOException e) { last = e; }
            finally { if (!accepted) socket.close(); }
        }
        throw last;
    }

    private DirectTransport(SSLSocket socket) throws IOException {
        this.socket = socket;
        input = new DataInputStream(socket.getInputStream());
        output = new DataOutputStream(socket.getOutputStream());
    }
    String read() throws IOException {
        int size = input.readInt();
        if (size < 1 || size > 16 * 1024 * 1024) throw new IOException("Invalid response size");
        byte[] bytes = new byte[size];
        input.readFully(bytes);
        return new String(bytes, StandardCharsets.UTF_8);
    }
    synchronized void write(String json) throws IOException {
        byte[] bytes = json.getBytes(StandardCharsets.UTF_8);
        if (bytes.length > 512 * 1024) throw new IOException("Request too large");
        output.writeInt(bytes.length);
        output.write(bytes);
        output.flush();
    }
    public void close() throws IOException { socket.close(); }
}
