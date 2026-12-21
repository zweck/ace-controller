package sh.ace.controller;

import java.io.File;
import java.io.IOException;
import java.io.OutputStream;
import java.util.Arrays;
import java.util.Base64;

/** Run under a heap smaller than the file. No Android device or picker needed. */
public final class FileDownloadTest {
    interface Action { void run() throws IOException; }

    static void reject(Action action) throws IOException {
        try { action.run(); } catch (IOException | IllegalArgumentException expected) { return; }
        throw new AssertionError("Should have failed");
    }

    public static void main(String[] args) throws IOException {
        File cache = new File(args[0], "downloads");
        if (!cache.mkdir()) throw new IOException("Could not create test directory");
        reject(() -> new FileDownload(cache, "../bad.zip", 1));
        reject(() -> new FileDownload(cache, "bad.zip", -1));
        reject(() -> new FileDownload(cache, "bad.zip", (2L << 30) + 1));
        try (FileDownload empty = new FileDownload(cache, "empty.txt", 0)) {
            empty.copyTo(OutputStream.nullOutputStream());
        }
        try (FileDownload partial = new FileDownload(cache, "cancel.zip", 4)) {
            reject(() -> partial.append(1, "AAAAAA=="));
            reject(() -> partial.append(0, "!!!!"));
            reject(() -> partial.append(0, "AAAA"));
            reject(() -> partial.copyTo(OutputStream.nullOutputStream()));
        }
        int size = 128 * 1024 * 1024 + 1;
        try (FileDownload file = new FileDownload(cache, "release.zip", size)) {
            byte[] chunk = new byte[FileDownload.CHUNK];
            for (int at = 0; at < size; at += chunk.length) {
                Arrays.fill(chunk, (byte) (at / chunk.length));
                int count = Math.min(chunk.length, size - at);
                file.append(at, Base64.getEncoder().encodeToString(Arrays.copyOf(chunk, count)));
                if (at == 0) {
                    reject(() -> file.append(0, "AA=="));
                    reject(() -> file.copyTo(OutputStream.nullOutputStream()));
                }
            }
            if (!file.complete() || cache.list().length != 0) throw new AssertionError("Temporary file leaked");
            int[] total = {0};
            file.copyTo(new OutputStream() {
                @Override public void write(int b) {
                    if ((byte)b != (byte)(total[0]++ / chunk.length)) throw new AssertionError("Wrong byte");
                }
            });
            if (total[0] != size) throw new AssertionError("Incomplete");
        }
        if (!cache.delete()) throw new AssertionError("Temporary file leaked");
        System.out.println("PASS Android staging, invalid chunks, cancellation, empty file and 128 MiB + 1 byte under a 24 MiB heap");
    }
}
