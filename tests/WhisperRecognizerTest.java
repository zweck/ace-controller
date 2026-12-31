package sh.ace.controller;

import java.io.IOException;
import java.nio.ByteBuffer;
import java.nio.ByteOrder;
import java.nio.file.Files;
import java.nio.file.Path;

/**
 * Pure-JVM unit tests for WhisperRecognizer's dB RMS metering, low-floor adaptive VAD,
 * and bounded software gain normalization. No Android device required.
 */
public final class WhisperRecognizerTest {
    private static void check(boolean cond, String msg) {
        if (!cond) throw new AssertionError(msg);
    }

    private static float webMicLevel(float normalizedRms) {
        float raw = Math.max(0f, Math.min(1f, (normalizedRms - 0.15f) / 0.75f));
        return Math.round(raw * 100f) / 100f;
    }

    private static float[] readWavPcm16(Path path) throws IOException {
        byte[] bytes = Files.readAllBytes(path);
        int samples = (bytes.length - 44) / 2;
        float[] pcm = new float[samples];
        ByteBuffer bb = ByteBuffer.wrap(bytes, 44, samples * 2).order(ByteOrder.LITTLE_ENDIAN);
        for (int i = 0; i < samples; i++) {
            pcm[i] = bb.getShort() / 32768.0f;
        }
        return pcm;
    }

    private static float frameRms(float[] buf, int off, int len) {
        double sum = 0.0;
        for (int i = 0; i < len; i++) {
            double v = buf[off + i];
            sum += v * v;
        }
        return (float) Math.sqrt(sum / Math.max(1, len));
    }

    private static float framePeak(float[] buf, int off, int len) {
        float peak = 0f;
        for (int i = 0; i < len; i++) {
            float av = Math.abs(buf[off + i]);
            if (av > peak) peak = av;
        }
        return peak;
    }

    public static void main(String[] args) throws IOException {
        // 1. Perceptual dB RMS metering: calm on room noise, clearly pulsing on quiet & normal speech.
        check(WhisperRecognizer.computeNormalizedRms(0f, 0.001f) == 0f, "Silence must map to 0");
        check(WhisperRecognizer.computeNormalizedRms(0.0008f, 0.0008f) == 0f, "Quiet room floor must map to 0");
        check(WhisperRecognizer.computeNormalizedRms(0.008f, 0.008f) == 0f, "Noisy room floor must map to 0");

        float soft = WhisperRecognizer.computeNormalizedRms(0.005f, 0.0008f);
        float moderate = WhisperRecognizer.computeNormalizedRms(0.012f, 0.0010f);
        float normal = WhisperRecognizer.computeNormalizedRms(0.025f, 0.0010f);
        float loud = WhisperRecognizer.computeNormalizedRms(0.10f, 0.0010f);
        check(webMicLevel(soft) >= 0.20f, "Soft VOICE_RECOGNITION speech (-46 dBFS) must pulse visibly, got norm=" + soft);
        check(webMicLevel(moderate) >= 0.45f, "Moderate speech (-38 dBFS) must pulse strongly, got norm=" + moderate);
        check(soft < moderate && moderate < normal && normal <= loud,
                "RMS meter must be monotonic: " + soft + ", " + moderate + ", " + normal + ", " + loud);
        check(webMicLevel(loud) >= 0.95f, "Loud speech must reach full halo, got norm=" + loud);

        float noisyRoomSpeech = WhisperRecognizer.computeNormalizedRms(0.025f, 0.008f);
        check(webMicLevel(noisyRoomSpeech) >= 0.30f,
                "Speech in a noisy room (+10 dB SNR) must still pulse visibly, got norm=" + noisyRoomSpeech);

        // 2. Adaptive VAD: ignores digital warmup zeros & steady room noise, catches quiet speech.
        WhisperRecognizer.VadState silentVad = new WhisperRecognizer.VadState();
        for (int i = 0; i < 10; i++) {
            check(!silentVad.update(0f, 0f, 40), "Digital zeros must never trigger VAD");
        }
        check(!silentVad.floorSeeded, "Digital zeros must not seed noiseFloor");
        for (int i = 0; i < 100; i++) {
            check(!silentVad.update(0.0008f, 0.0020f, 40), "Quiet room noise must not trigger VAD");
        }
        check(!silentVad.speechStarted, "Room noise must not start speech");
        check(silentVad.noiseFloor < 0.0012f, "noiseFloor should adapt down to quiet room, got " + silentVad.noiseFloor);

        // Steady loud background noise (AC / cafe hum) adapts noiseFloor without false triggers.
        WhisperRecognizer.VadState cafeVad = new WhisperRecognizer.VadState();
        cafeVad.noiseFloor = 0.010f;
        cafeVad.floorSeeded = true;
        for (int i = 0; i < 50; i++) {
            cafeVad.update(0.010f, 0.022f, 40);
        }
        check(!cafeVad.speechStarted, "Steady 0.010 ambient noise must not trigger VAD");
        check(cafeVad.update(0.030f, 0.070f, 40), "Speech above ambient noise should be voiced");
        check(cafeVad.update(0.030f, 0.070f, 40), "Second voiced frame should start speech");
        check(cafeVad.speechStarted, "Speech above noisy room floor must trigger VAD");

        // 3. Real speech (jfk.wav) attenuated to quiet Samsung vr-main-mic level (0.08x, ~-42 dBFS).
        if (args.length > 0 && Files.exists(Path.of(args[0]))) {
            float[] jfk = readWavPcm16(Path.of(args[0]));
            float[] quietJfk = new float[jfk.length];
            for (int i = 0; i < jfk.length; i++) quietJfk[i] = jfk[i] * 0.08f;

            WhisperRecognizer.VadState quietVad = new WhisperRecognizer.VadState();
            // Simulate 80 ms HAL mute warmup + 240 ms quiet room floor before speaking.
            quietVad.update(0f, 0f, 40);
            quietVad.update(0f, 0f, 40);
            for (int i = 0; i < 6; i++) quietVad.update(0.0007f, 0.0018f, 40);

            float maxMicLevel = 0f;
            int triggeredAtFrame = -1;
            for (int off = 0, frameIdx = 0; off + 640 <= quietJfk.length; off += 640, frameIdx++) {
                float r = frameRms(quietJfk, off, 640);
                float p = framePeak(quietJfk, off, 640);
                quietVad.update(r, p, 40);
                float lvl = webMicLevel(WhisperRecognizer.computeNormalizedRms(r, quietVad.noiseFloor));
                if (lvl > maxMicLevel) maxMicLevel = lvl;
                if (triggeredAtFrame < 0 && quietVad.speechStarted) triggeredAtFrame = frameIdx;
            }
            check(quietVad.speechStarted, "Quiet 0.08x jfk.wav (~-42 dBFS) must trigger VAD");
            check(triggeredAtFrame >= 0 && triggeredAtFrame < 40,
                    "Quiet jfk.wav should trigger quickly, got frame=" + triggeredAtFrame);
            check(maxMicLevel >= 0.45f,
                    "Quiet 0.08x jfk.wav must animate mic halo strongly, got maxMicLevel=" + maxMicLevel);

            float[] boosted = WhisperRecognizer.normalizeForWhisper(quietJfk);
            float boostedPeak = framePeak(boosted, 0, boosted.length);
            float boostedRms = frameRms(boosted, 0, boosted.length);
            check(boostedPeak >= 0.15f && boostedPeak <= 0.98f,
                    "Normalized quiet speech peak should be healthy, got " + boostedPeak);
            check(boostedRms >= 0.04f,
                    "Normalized quiet speech RMS should be healthy, got " + boostedRms);
        }

        // 4. Gain normalization safety: never amplify digital silence; keep healthy audio untouched.
        float[] digitalSilence = new float[3200];
        for (int i = 0; i < digitalSilence.length; i++) digitalSilence[i] = (i % 2 == 0 ? 0.0001f : -0.0001f);
        float[] keptSilence = WhisperRecognizer.normalizeForWhisper(digitalSilence);
        check(framePeak(keptSilence, 0, keptSilence.length) < 0.001f,
                "Near-silence must not be amplified");

        float[] healthy = new float[3200];
        for (int i = 0; i < healthy.length; i++) healthy[i] = (float) (0.35 * Math.sin(i * 0.1));
        float[] keptHealthy = WhisperRecognizer.normalizeForWhisper(healthy);
        check(keptHealthy == healthy, "Healthy-level audio should pass through untouched");

        ByteBuffer pcm = ByteBuffer.wrap(WhisperRecognizer.pcm16(new float[]{-1.1f, -0.5f, 0f, 0.5f, 1.1f}))
                .order(ByteOrder.LITTLE_ENDIAN);
        for (int expected : new int[]{-32768, -16384, 0, 16384, 32767}) {
            check(pcm.getShort() == expected, "Host audio should use saturated little-endian PCM16");
        }
        WhisperRecognizer.HostRequest reply = new WhisperRecognizer.HostRequest(1);
        reply.complete("First transcript.");
        reply.complete("Late transcript.");
        check("First transcript.".equals(reply.await(20)), "Duplicate host replies must be ignored");
        WhisperRecognizer.HostRequest silent = new WhisperRecognizer.HostRequest(2);
        silent.complete("");
        check("".equals(silent.await(20)), "A silent host transcript is final");
        WhisperRecognizer.HostRequest unavailable = new WhisperRecognizer.HostRequest(3);
        unavailable.complete(null);
        check(unavailable.await(20) == null, "Host failure must request native fallback");
        check(new WhisperRecognizer.HostRequest(4).await(1) == null, "Timeout must request native fallback");

        System.out.println("PASS WhisperRecognizer metering, VAD, gain, host audio and reply handling");
    }
}
