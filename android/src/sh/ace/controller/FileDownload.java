package sh.ace.controller;

import java.io.Closeable;
import java.io.File;
import java.io.IOException;
import java.io.OutputStream;
import java.io.RandomAccessFile;
import java.util.Base64;
import java.util.UUID;

/** Bounded staging for one user-initiated save. No paths come from JavaScript. */
final class FileDownload implements Closeable {
    static final int CHUNK = 384 * 1024;
    private static final long LIMIT = 2L * 1024 * 1024 * 1024;
    final String id = UUID.randomUUID().toString();
    final String name;
    private final long size;
    private final RandomAccessFile data;
    private long written;

    FileDownload(File cache, String name, long size) throws IOException {
        if (name == null || name.isEmpty() || name.length() > 255 || name.contains("/")
                || name.contains("\\") || name.contains("\0") || size < 0 || size > LIMIT)
            throw new IOException("Invalid file");
        this.name = name;
        this.size = size;
        if (cache == null || cache.getUsableSpace() < size) throw new IOException("Insufficient storage");
        File temp = File.createTempFile("ace-save-", ".tmp", cache);
        data = new RandomAccessFile(temp, "rw");
        // Android keeps the open descriptor usable. There is no named
        // partial file to clean up after cancellation or process death.
        if (!temp.delete()) {
            close();
            throw new IOException("Could not unlink temporary file");
        }
    }

    void append(long offset, String encoded) throws IOException {
        if (offset != written || written == size || encoded == null || encoded.length() > CHUNK / 3 * 4)
            throw new IOException("Invalid chunk");
        byte[] bytes = Base64.getDecoder().decode(encoded);
        if (bytes.length != Math.min(CHUNK, size - written)) throw new IOException("Wrong chunk size");
        data.write(bytes);
        written += bytes.length;
    }

    boolean complete() { return written == size; }

    void copyTo(OutputStream out) throws IOException {
        if (!complete()) throw new IOException("Incomplete download");
        data.seek(0);
        byte[] buffer = new byte[64 * 1024];
        for (long remaining = size; remaining > 0;) {
            int count = (int) Math.min(buffer.length, remaining);
            data.readFully(buffer, 0, count);
            out.write(buffer, 0, count);
            remaining -= count;
        }
    }

    @Override public void close() {
        try { data.close(); } catch (IOException ignored) {}
    }
}
