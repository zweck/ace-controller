package sh.ace.controller;

import java.io.BufferedReader;
import java.io.InputStreamReader;
import java.io.IOException;
import java.nio.charset.StandardCharsets;

/** Expose the exact APK transport to a browser test through stdin/stdout. */
public final class DirectClient {
    public static void main(String[] args) throws Exception {
        BufferedReader lines = new BufferedReader(new InputStreamReader(System.in, StandardCharsets.UTF_8));
        String host = lines.readLine(), pin = lines.readLine(), device = lines.readLine(), invite = lines.readLine();
        try (DirectTransport transport = DirectTransport.connect(host, pin, device, invite.isEmpty() ? null : invite)) {
            System.out.println("ready");
            Thread writer = new Thread(() -> {
                try {
                    for (String call; (call = lines.readLine()) != null;) transport.write(call);
                    transport.close();
                } catch (IOException e) { /* peer closed */ }
            });
            writer.setDaemon(true);
            writer.start();
            for (;;) System.out.println(transport.read());
        } catch (DirectTransport.Denied denied) {
            System.out.println("denied");
        } catch (DirectTransport.IdentityChanged wrongPin) {
            System.out.println("identity");
        } catch (IOException closed) {
            System.out.println("offline");
        }
    }
}
