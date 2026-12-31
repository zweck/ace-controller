package sh.ace.controller;

import android.content.Context;
import android.content.res.AssetManager;
import android.media.AudioFormat;
import android.media.AudioRecord;
import android.media.MediaRecorder;
import android.os.Handler;
import android.os.Looper;
import android.speech.SpeechRecognizer;
import android.util.Base64;
import android.util.Log;

import java.io.IOException;
import java.io.InputStream;
import java.util.ArrayDeque;
import java.util.Arrays;
import java.util.Locale;
import java.util.concurrent.ExecutorService;
import java.util.concurrent.Executors;
import java.util.concurrent.CountDownLatch;
import java.util.concurrent.TimeUnit;
import java.util.concurrent.atomic.AtomicBoolean;
import java.util.concurrent.atomic.AtomicInteger;

/**
 * On-device speech-to-text powered by bundled whisper.cpp (ggml-tiny.en-q5_1.bin)
 * over Android NDK JNI + 16 kHz mono AudioRecord.
 */
final class WhisperRecognizer {
    static final String ASSET_PATH = "whisper/ggml-tiny.en-q5_1.bin";
    private static final String LOG_TAG = "AceWhisper";

    private static final int SAMPLE_RATE = 16000;
    private static final int FRAME_SAMPLES = 640; // 40 ms
    private static final int PRE_ROLL_FRAMES = 8; // 320 ms
    private static final int MAX_SEGMENT_SAMPLES = SAMPLE_RATE * 22; // 22 s
    private static final int MIN_SPEECH_SAMPLES = SAMPLE_RATE / 5;   // 200 ms
    private static final int DRAFT_PAUSE_COMMIT_MS = 1400;
    private static final int TURN_ENDPOINT_MS = 1100;
    private static final int TURN_NO_SPEECH_MS = 12000;
    private static final long PARTIAL_INTERVAL_MS = 950;
    private static final int PARTIAL_MIN_NEW_SAMPLES = (SAMPLE_RATE * 48) / 100;
    private static final long IDLE_EVICT_MS = 5L * 60L * 1000L;
    private static final int ZERO_SIGNAL_FALLBACK_FRAMES = 15; // 600 ms of digital zeros -> fallback to MIC

    // Low-floor adaptive VAD constants tuned for unamplified VOICE_RECOGNITION inputs as well as AGC mics.
    static final float INITIAL_NOISE_FLOOR = 0.0015f;
    static final float MIN_NOISE_FLOOR = 0.0003f;
    static final float MAX_NOISE_FLOOR = 0.035f;
    static final float MIN_ONSET_THRESHOLD = 0.0035f;
    static final float MIN_CONTINUE_THRESHOLD = 0.0022f;
    static final float FALLBACK_MIN_PEAK = 0.0020f;
    static final float FALLBACK_MIN_FRAME_RMS = 0.0008f;

    private static final boolean NATIVE_LOADED;

    static {
        boolean ok = false;
        try {
            System.loadLibrary("ace_whisper");
            ok = true;
        } catch (UnsatisfiedLinkError ignored) {
            ok = false;
        }
        NATIVE_LOADED = ok;
    }

    private static native long nativeInitFromAsset(AssetManager assetManager, String assetPath);
    private static native void nativeFree(long handlePtr);
    private static native void nativeAbort(long handlePtr);
    private static native String nativeTranscribe(
            long handlePtr,
            float[] pcm,
            int sampleCount,
            int numThreads,
            boolean singleSegment
    );
    private static native String nativeVersion();

    interface Listener {
        void onRms(int sessionId, float normalizedRms);
        void onPartial(int sessionId, String text);
        void onHostAudio(int sessionId, int job, String pcm16);
        void onSegment(int sessionId, String text, float seconds);
        void onResult(int sessionId, String text, int errorCode, float seconds);
    }

    private final Context appContext;
    private final Handler mainHandler = new Handler(Looper.getMainLooper());
    private final ExecutorService whisperExec = Executors.newSingleThreadExecutor(r -> {
        Thread t = new Thread(r, "ACE whisper");
        t.setDaemon(true);
        return t;
    });
    private final int numThreads;
    private final AtomicInteger generation = new AtomicInteger(0);
    private final Runnable idleEvictTask = this::evictIdleModel;

    private volatile long nativeHandle = 0;
    private volatile CaptureSession activeSession;
    private volatile Thread lastCaptureThread;

    WhisperRecognizer(Context context) {
        this.appContext = context.getApplicationContext();
        int cores = Runtime.getRuntime().availableProcessors();
        this.numThreads = Math.max(2, Math.min(4, cores));
    }

    static boolean isAvailable(Context context) {
        if (!NATIVE_LOADED || context == null) return false;
        try (InputStream is = context.getAssets().open(ASSET_PATH)) {
            return is != null;
        } catch (IOException ignored) {
            return false;
        }
    }

    static String version() {
        return NATIVE_LOADED ? nativeVersion() : "";
    }

    /**
     * Converts raw PCM RMS + adaptive room floor into a perceptual dB-scaled 0..1 level
     * compatible with ACE's web mic meter (which applies a 0.15 floor like SpeechRecognizer dB).
     */
    static float computeNormalizedRms(float rms, float noiseFloor) {
        if (!Float.isFinite(rms) || rms <= 1e-6f) return 0f;
        float floor = Float.isFinite(noiseFloor) ? Math.max(noiseFloor, 0.0005f) : 0.0005f;
        float db = (float) (20.0 * Math.log10(rms));
        float floorDb = (float) (20.0 * Math.log10(floor));
        // Absolute loudness: -56 dBFS -> 0.0, -18 dBFS -> 1.0
        float absNorm = (db + 56f) / 38f;
        // Relative above ambient floor: +1.5 dB -> 0.0, +24 dB -> 1.0
        float relNorm = (db - (floorDb + 1.5f)) / 22.5f;
        float norm = Math.min(absNorm, relNorm);
        if (norm <= 0f) return 0f;
        if (norm >= 1f) return 1f;
        return (float) Math.pow(norm, 0.72);
    }

    /**
     * Applies bounded software gain normalization to quiet speech captures so unamplified
     * VOICE_RECOGNITION recordings reach healthy Whisper levels without amplifying digital silence.
     */
    static float[] normalizeForWhisper(float[] audio) {
        if (audio == null || audio.length == 0) return audio;
        float peak = 0f;
        double sumSq = 0.0;
        for (float v : audio) {
            float av = Math.abs(v);
            if (av > peak) peak = av;
            sumSq += (double) v * (double) v;
        }
        float rms = (float) Math.sqrt(sumSq / audio.length);
        if (peak < 0.0015f || rms < 0.0004f) {
            return audio;
        }
        if (peak >= 0.25f && rms >= 0.04f) {
            return audio;
        }
        float targetByPeak = 0.55f / peak;
        float targetByRms = 0.08f / rms;
        float gain = Math.min(16.0f, Math.min(targetByPeak, targetByRms));
        if (gain <= 1.15f) {
            return audio;
        }
        float[] out = new float[audio.length];
        for (int i = 0; i < audio.length; i++) {
            float scaled = audio[i] * gain;
            if (scaled > 0.98f) scaled = 0.98f;
            else if (scaled < -0.98f) scaled = -0.98f;
            out[i] = scaled;
        }
        return out;
    }

    /** Pure-Java adaptive VAD state with hysteresis and peak assist for unit testing and capture. */
    static final class VadState {
        float noiseFloor = INITIAL_NOISE_FLOOR;
        boolean floorSeeded = false;
        boolean speechStarted = false;
        int voicedStreak = 0;
        int silenceMs = 0;
        int idleMs = 0;
        int voicedFrames = 0;

        boolean update(float rms, float peak, int elapsedMs) {
            float baseThreshold = speechStarted
                    ? Math.max(MIN_CONTINUE_THRESHOLD, noiseFloor * 1.5f)
                    : Math.max(MIN_ONSET_THRESHOLD, noiseFloor * 2.2f);
            boolean voiced = rms >= baseThreshold
                    || (peak >= baseThreshold * 2.8f && rms >= baseThreshold * 0.65f);

            if (voiced) {
                voicedFrames++;
                idleMs = 0;
                silenceMs = 0;
                voicedStreak++;
                if (!speechStarted && voicedStreak >= 2) {
                    speechStarted = true;
                }
            } else {
                voicedStreak = 0;
                if (speechStarted) {
                    silenceMs += elapsedMs;
                } else {
                    idleMs += elapsedMs;
                    if (rms > 1e-5f) {
                        if (!floorSeeded) {
                            noiseFloor = Math.max(MIN_NOISE_FLOOR, Math.min(0.008f, rms));
                            floorSeeded = true;
                        } else if (rms < noiseFloor) {
                            noiseFloor = Math.max(MIN_NOISE_FLOOR, noiseFloor * 0.80f + rms * 0.20f);
                        } else {
                            noiseFloor = Math.min(MAX_NOISE_FLOOR, noiseFloor * 0.96f + rms * 0.04f);
                        }
                    }
                }
            }
            return voiced;
        }

        void resetSegment() {
            speechStarted = false;
            voicedStreak = 0;
            silenceMs = 0;
        }
    }

    synchronized void start(int sessionId, boolean draft, boolean host, Listener listener) {
        Thread priorThread = lastCaptureThread;
        cancel();
        if (!isAvailable(appContext)) {
            mainHandler.post(() -> listener.onResult(sessionId, "", SpeechRecognizer.ERROR_CLIENT, 0));
            return;
        }
        mainHandler.removeCallbacks(idleEvictTask);
        final int gen = generation.incrementAndGet();
        CaptureSession session = new CaptureSession(gen, sessionId, draft, host, listener, priorThread);
        activeSession = session;

        // Warm the bundled model on the worker thread while audio capture starts.
        if (!host) whisperExec.execute(() -> ensureModelLoaded());
        session.start();
        lastCaptureThread = session.thread;
    }

    synchronized void stop(int sessionId) {
        CaptureSession session = activeSession;
        if (session != null && session.sessionId == sessionId) {
            session.requestStop();
        }
    }

    synchronized void finishLocally(int sessionId) {
        CaptureSession session = activeSession;
        if (session == null || session.sessionId != sessionId) return;
        session.hostFailed = true;
        session.requestStop();
        HostRequest request = session.pending;
        if (request != null) request.complete(null);
    }

    void completeHostTranscription(int sessionId, int job, String text) {
        CaptureSession session = activeSession;
        if (session == null || session.sessionId != sessionId) return;
        HostRequest request = session.pending;
        if (request != null && request.job == job) request.complete(text);
    }

    synchronized void cancel() {
        generation.incrementAndGet();
        CaptureSession session = activeSession;
        activeSession = null;
        if (session != null) {
            session.cancel();
        }
        long handle = nativeHandle;
        if (handle != 0) {
            nativeAbort(handle);
        }
        scheduleIdleEviction();
    }

    synchronized void shutdown() {
        cancel();
        mainHandler.removeCallbacks(idleEvictTask);
        whisperExec.execute(() -> {
            long h = nativeHandle;
            nativeHandle = 0;
            if (h != 0) nativeFree(h);
        });
        whisperExec.shutdown();
    }

    private long ensureModelLoaded() {
        long h = nativeHandle;
        if (h != 0) return h;
        h = nativeInitFromAsset(appContext.getAssets(), ASSET_PATH);
        nativeHandle = h;
        return h;
    }

    private void scheduleIdleEviction() {
        mainHandler.removeCallbacks(idleEvictTask);
        mainHandler.postDelayed(idleEvictTask, IDLE_EVICT_MS);
    }

    private void evictIdleModel() {
        if (activeSession != null) return;
        whisperExec.execute(() -> {
            if (activeSession != null) return;
            long h = nativeHandle;
            nativeHandle = 0;
            if (h != 0) nativeFree(h);
        });
    }

    private boolean isCurrent(int gen) {
        return generation.get() == gen;
    }

    private static final class RecorderHandle {
        final AudioRecord recorder;
        final int source;

        RecorderHandle(AudioRecord recorder, int source) {
            this.recorder = recorder;
            this.source = source;
        }
    }

    static byte[] pcm16(float[] audio) {
        byte[] bytes = new byte[audio.length * 2];
        for (int i = 0; i < audio.length; i++) {
            int value = Math.max(-32768, Math.min(32767, Math.round(audio[i] * 32768f)));
            bytes[2 * i] = (byte) value;
            bytes[2 * i + 1] = (byte) (value >> 8);
        }
        return bytes;
    }

    static final class HostRequest {
        final int job;
        final CountDownLatch done = new CountDownLatch(1);
        private String result;

        HostRequest(int job) { this.job = job; }

        synchronized void complete(String text) {
            if (done.getCount() == 0) return;
            result = text;
            done.countDown();
        }

        String await(long timeoutMs) {
            try {
                return done.await(timeoutMs, TimeUnit.MILLISECONDS) ? result : null;
            } catch (InterruptedException e) {
                Thread.currentThread().interrupt();
                return null;
            }
        }
    }

    private final class CaptureSession {
        final int gen;
        final int sessionId;
        final boolean draft;
        final boolean host;
        final Listener listener;
        final Thread priorThread;

        private final AtomicBoolean running = new AtomicBoolean(true);
        private final AtomicBoolean cancelled = new AtomicBoolean(false);
        private final AtomicBoolean partialInFlight = new AtomicBoolean(false);
        private volatile AudioRecord recorder;
        private volatile HostRequest pending;
        private int nextJob;
        private volatile boolean hostFailed;
        private Thread thread;

        CaptureSession(int gen, int sessionId, boolean draft, boolean host, Listener listener, Thread priorThread) {
            this.gen = gen;
            this.sessionId = sessionId;
            this.draft = draft;
            this.host = host;
            this.listener = listener;
            this.priorThread = priorThread;
        }

        void start() {
            thread = new Thread(this::captureLoop, "ACE whisper mic");
            thread.start();
        }

        void requestStop() {
            running.set(false);
            stopRecorderQuietly();
        }

        void cancel() {
            cancelled.set(true);
            HostRequest request = pending;
            if (request != null) request.complete(null);
            running.set(false);
            stopRecorderQuietly();
            if (thread != null) thread.interrupt();
        }

        private void stopRecorderQuietly() {
            AudioRecord r = recorder;
            if (r != null) {
                try {
                    if (r.getRecordingState() == AudioRecord.RECORDSTATE_RECORDING) {
                        r.stop();
                    }
                } catch (IllegalStateException ignored) {}
            }
        }

        private AudioRecord createRecorderForSource(int source) {
            int minBytes = AudioRecord.getMinBufferSize(
                    SAMPLE_RATE,
                    AudioFormat.CHANNEL_IN_MONO,
                    AudioFormat.ENCODING_PCM_16BIT
            );
            int bufBytes = Math.max(Math.max(minBytes, 0) * 2, FRAME_SAMPLES * 2 * 8);
            try {
                AudioRecord candidate = new AudioRecord(
                        source,
                        SAMPLE_RATE,
                        AudioFormat.CHANNEL_IN_MONO,
                        AudioFormat.ENCODING_PCM_16BIT,
                        bufBytes
                );
                if (candidate.getState() == AudioRecord.STATE_INITIALIZED) {
                    return candidate;
                }
                candidate.release();
            } catch (IllegalArgumentException | SecurityException ignored) {}
            return null;
        }

        private RecorderHandle openInitialRecorder() {
            int[] sources = new int[] {
                    MediaRecorder.AudioSource.VOICE_RECOGNITION,
                    MediaRecorder.AudioSource.MIC,
            };
            for (int source : sources) {
                AudioRecord candidate = createRecorderForSource(source);
                if (candidate != null) {
                    return new RecorderHandle(candidate, source);
                }
            }
            return null;
        }

        private boolean startRecorder(AudioRecord rec) {
            try {
                rec.startRecording();
                return rec.getRecordingState() == AudioRecord.RECORDSTATE_RECORDING;
            } catch (IllegalStateException ignored) {
                return false;
            }
        }

        private void releaseRecorder(AudioRecord rec) {
            if (rec == null) return;
            try {
                if (rec.getRecordingState() == AudioRecord.RECORDSTATE_RECORDING) {
                    rec.stop();
                }
            } catch (IllegalStateException ignored) {}
            try {
                rec.release();
            } catch (RuntimeException ignored) {}
        }

        private void captureLoop() {
            if (priorThread != null && priorThread != Thread.currentThread() && priorThread.isAlive()) {
                try {
                    priorThread.join(250);
                } catch (InterruptedException ignored) {
                    if (cancelled.get() || !isCurrent(gen)) return;
                }
            }
            if (cancelled.get() || !isCurrent(gen)) return;

            RecorderHandle opened = openInitialRecorder();
            if (opened == null) {
                Log.w(LOG_TAG, "session=" + sessionId + " AudioRecord initialization failed");
                if (!cancelled.get() && isCurrent(gen)) {
                    mainHandler.post(() -> listener.onResult(sessionId, "", SpeechRecognizer.ERROR_AUDIO, 0));
                }
                return;
            }
            AudioRecord rec = opened.recorder;
            int activeSource = opened.source;
            recorder = rec;
            if (!startRecorder(rec)) {
                releaseRecorder(rec);
                recorder = null;
                Log.w(LOG_TAG, "session=" + sessionId + " AudioRecord startRecording failed (source=" + activeSource + ")");
                if (!cancelled.get() && isCurrent(gen)) {
                    mainHandler.post(() -> listener.onResult(sessionId, "", SpeechRecognizer.ERROR_AUDIO, 0));
                }
                return;
            }

            long startedAt = System.currentTimeMillis();
            short[] pcm16 = new short[FRAME_SAMPLES];
            float[][] preRoll = new float[PRE_ROLL_FRAMES][];
            int preRollCount = 0;
            int preRollHead = 0;

            ArrayDeque<float[]> fallbackFrames = new ArrayDeque<>();
            int fallbackSamples = 0;

            float[] segment = new float[SAMPLE_RATE * 6];
            int segmentLen = 0;
            VadState vad = new VadState();
            boolean committedAnySegment = false;
            int lastPartialSamples = 0;
            long lastPartialAt = 0;
            int endError = 0;

            int frameCount = 0;
            int zeroSignalFrames = 0;
            boolean switchedToMic = false;
            float maxRms = 0f;
            float maxPeak = 0f;
            float lastSentRms = -1f;

            try {
                while (running.get() && !cancelled.get() && isCurrent(gen)) {
                    int read = rec.read(pcm16, 0, FRAME_SAMPLES);
                    if (read < 0) {
                        if (running.get() && !cancelled.get()) {
                            Log.w(LOG_TAG, "session=" + sessionId + " AudioRecord.read error=" + read);
                            endError = SpeechRecognizer.ERROR_AUDIO;
                        }
                        break;
                    }
                    if (read == 0) {
                        if (!running.get() || cancelled.get()) break;
                        continue;
                    }

                    frameCount++;
                    float[] frame = new float[read];
                    double sumSq = 0.0;
                    float framePeak = 0f;
                    for (int i = 0; i < read; i++) {
                        float v = pcm16[i] / 32768.0f;
                        frame[i] = v;
                        float av = Math.abs(v);
                        if (av > framePeak) framePeak = av;
                        sumSq += (double) v * (double) v;
                    }
                    float rms = (float) Math.sqrt(sumSq / read);
                    if (rms > maxRms) maxRms = rms;
                    if (framePeak > maxPeak) maxPeak = framePeak;

                    // If VOICE_RECOGNITION delivers only digital zeros past HAL warmup, switch to MIC.
                    if (framePeak == 0f) {
                        zeroSignalFrames++;
                        if (!switchedToMic
                                && activeSource == MediaRecorder.AudioSource.VOICE_RECOGNITION
                                && zeroSignalFrames >= ZERO_SIGNAL_FALLBACK_FRAMES
                                && running.get() && !cancelled.get()) {
                            AudioRecord fallbackRec = createRecorderForSource(MediaRecorder.AudioSource.MIC);
                            if (fallbackRec != null && startRecorder(fallbackRec)) {
                                Log.w(LOG_TAG, "session=" + sessionId
                                        + " VOICE_RECOGNITION produced " + zeroSignalFrames
                                        + " zero frames; switching to AudioSource.MIC");
                                recorder = fallbackRec;
                                releaseRecorder(rec);
                                rec = fallbackRec;
                                activeSource = MediaRecorder.AudioSource.MIC;
                                switchedToMic = true;
                                zeroSignalFrames = 0;
                                continue;
                            } else if (fallbackRec != null) {
                                releaseRecorder(fallbackRec);
                                switchedToMic = true;
                            }
                        }
                    } else {
                        zeroSignalFrames = 0;
                    }

                    int elapsedMs = Math.max(1, (read * 1000) / SAMPLE_RATE);
                    boolean wasStarted = vad.speechStarted;
                    boolean voiced = vad.update(rms, framePeak, elapsedMs);

                    final float normRms = computeNormalizedRms(rms, vad.noiseFloor);
                    if (normRms > 0f || lastSentRms > 0f || lastSentRms < 0f) {
                        lastSentRms = normRms;
                        mainHandler.post(() -> {
                            if (!cancelled.get() && isCurrent(gen)) {
                                listener.onRms(sessionId, normRms);
                            }
                        });
                    }

                    if (!wasStarted && vad.speechStarted) {
                        for (int i = 0; i < preRollCount; i++) {
                            int idx = (preRollHead - preRollCount + i + PRE_ROLL_FRAMES) % PRE_ROLL_FRAMES;
                            float[] pre = preRoll[idx];
                            if (pre != null) {
                                segment = ensureCapacity(segment, segmentLen + pre.length);
                                System.arraycopy(pre, 0, segment, segmentLen, pre.length);
                                segmentLen += pre.length;
                            }
                        }
                        preRollCount = 0;
                        fallbackFrames.clear();
                        fallbackSamples = 0;
                    } else if (!vad.speechStarted) {
                        preRoll[preRollHead] = frame;
                        preRollHead = (preRollHead + 1) % PRE_ROLL_FRAMES;
                        if (preRollCount < PRE_ROLL_FRAMES) preRollCount++;
                    }

                    if (!vad.speechStarted && !committedAnySegment) {
                        fallbackFrames.addLast(frame);
                        fallbackSamples += frame.length;
                        while (fallbackSamples > MAX_SEGMENT_SAMPLES && !fallbackFrames.isEmpty()) {
                            fallbackSamples -= fallbackFrames.removeFirst().length;
                        }
                    }

                    if (vad.speechStarted) {
                        int remainingCap = MAX_SEGMENT_SAMPLES - segmentLen;
                        int take = Math.min(read, Math.max(0, remainingCap));
                        if (take > 0) {
                            segment = ensureCapacity(segment, segmentLen + take);
                            System.arraycopy(frame, 0, segment, segmentLen, take);
                            segmentLen += take;
                        }

                        if (draft) {
                            if (vad.silenceMs >= DRAFT_PAUSE_COMMIT_MS || segmentLen >= MAX_SEGMENT_SAMPLES) {
                                final float[] snap = normalizeForWhisper(Arrays.copyOf(segment, segmentLen));
                                segmentLen = 0;
                                vad.resetSegment();
                                lastPartialSamples = 0;
                                lastPartialAt = 0;
                                committedAnySegment = true;
                                fallbackFrames.clear();
                                fallbackSamples = 0;
                                submitSegmentDecode(snap);
                            } else if (!host) {
                                long now = System.currentTimeMillis();
                                if (segmentLen >= MIN_SPEECH_SAMPLES
                                        && now - lastPartialAt >= PARTIAL_INTERVAL_MS
                                        && segmentLen - lastPartialSamples >= PARTIAL_MIN_NEW_SAMPLES
                                        && partialInFlight.compareAndSet(false, true)) {
                                    lastPartialSamples = segmentLen;
                                    lastPartialAt = now;
                                    final float[] snap = normalizeForWhisper(Arrays.copyOf(segment, segmentLen));
                                    submitPartialDecode(snap);
                                }
                            }
                        } else {
                            if (vad.silenceMs >= TURN_ENDPOINT_MS || segmentLen >= MAX_SEGMENT_SAMPLES) {
                                break;
                            }
                            // Hands-free turns use only the final result.
                        }
                    } else if (!draft && vad.idleMs >= TURN_NO_SPEECH_MS) {
                        endError = SpeechRecognizer.ERROR_SPEECH_TIMEOUT;
                        break;
                    }
                }
            } finally {
                releaseRecorder(rec);
                recorder = null;
            }

            if (cancelled.get() || !isCurrent(gen)) {
                return;
            }

            boolean usedFallback = false;
            float[] rawFinal = (vad.speechStarted && segmentLen >= MIN_SPEECH_SAMPLES)
                    ? Arrays.copyOf(segment, segmentLen)
                    : null;
            // If the user explicitly stopped dictation before VAD fired, transcribe non-silent captured audio.
            if (rawFinal == null && !running.get() && !committedAnySegment && fallbackSamples >= MIN_SPEECH_SAMPLES) {
                float fbPeak = 0f;
                float fbMaxFrameRms = 0f;
                for (float[] f : fallbackFrames) {
                    double s2 = 0.0;
                    for (float v : f) {
                        float av = Math.abs(v);
                        if (av > fbPeak) fbPeak = av;
                        s2 += (double) v * (double) v;
                    }
                    float fr = (float) Math.sqrt(s2 / Math.max(1, f.length));
                    if (fr > fbMaxFrameRms) fbMaxFrameRms = fr;
                }
                if (fbPeak >= FALLBACK_MIN_PEAK && fbMaxFrameRms >= FALLBACK_MIN_FRAME_RMS) {
                    rawFinal = concatFrames(fallbackFrames, fallbackSamples);
                    usedFallback = true;
                }
            }

            final float[] finalAudio = rawFinal != null ? normalizeForWhisper(rawFinal) : null;
            final int finalErr = endError;
            final int logSource = activeSource;
            final int logFrames = frameCount;
            final long captureMs = System.currentTimeMillis() - startedAt;
            final float logMaxRms = maxRms;
            final float logMaxPeak = maxPeak;
            final float logNoiseFloor = vad.noiseFloor;
            final int logVoicedFrames = vad.voicedFrames;
            final boolean logSpeechStarted = vad.speechStarted;
            final boolean logUsedFallback = usedFallback;

            whisperExec.execute(() -> {
                if (cancelled.get() || !isCurrent(gen)) return;
                String text = "";
                int err = finalErr;
                long decodeMs = 0;
                if (finalAudio != null) {
                    long t0 = System.currentTimeMillis();
                    String raw = decode(finalAudio);
                    decodeMs = System.currentTimeMillis() - t0;
                    text = raw != null ? raw.trim() : "";
                    if (raw == null) err = SpeechRecognizer.ERROR_CLIENT;
                }
                Log.i(LOG_TAG, String.format(
                        Locale.US,
                        "session=%d done draft=%b src=%d ms=%d frames=%d voiced=%d maxRms=%.4f maxPeak=%.4f floor=%.4f speech=%b fallback=%b decodeMs=%d chars=%d err=%d",
                        sessionId, draft, logSource, captureMs, logFrames, logVoicedFrames,
                        logMaxRms, logMaxPeak, logNoiseFloor, logSpeechStarted, logUsedFallback,
                        decodeMs, text.length(), err
                ));
                if (cancelled.get() || !isCurrent(gen)) return;
                synchronized (WhisperRecognizer.this) {
                    if (activeSession == CaptureSession.this) {
                        activeSession = null;
                    }
                }
                scheduleIdleEviction();
                final String delivered = text;
                final int deliveredErr = err;
                mainHandler.post(() -> {
                    if (!cancelled.get() && isCurrent(gen)) {
                        listener.onResult(sessionId, delivered, deliveredErr,
                                finalAudio == null ? 0f : (float) finalAudio.length / SAMPLE_RATE);
                    }
                });
            });
        }

        // Runs only on the serial decoder executor. Capture continues through
        // a pause, and a failed request reuses this exact clip for local JNI.
        private String decode(float[] audio) {
            if (host && !hostFailed) {
                HostRequest request = new HostRequest(++nextJob);
                pending = request;
                if (cancelled.get() || !isCurrent(gen)) return null;
                if (hostFailed) request.complete(null);
                String encoded = Base64.encodeToString(pcm16(audio), Base64.NO_WRAP);
                mainHandler.post(() -> {
                    if (!hostFailed && pending == request && !cancelled.get() && isCurrent(gen)) {
                        listener.onHostAudio(sessionId, request.job, encoded);
                    }
                });
                // The web bridge sets the decode deadline. Its initial probe
                // can take 3 s, followed by up to 16.5 s for a cold worker.
                String result = request.await(20000);
                pending = null;
                if (result != null) return result;
                hostFailed = true;
            }
            if (cancelled.get() || !isCurrent(gen)) return null;
            long handle = ensureModelLoaded();
            if (handle == 0) return null;
            return nativeTranscribe(handle, audio, audio.length, numThreads, false);
        }

        private void submitPartialDecode(final float[] snap) {
            whisperExec.execute(() -> {
                try {
                    if (cancelled.get() || !running.get() || !isCurrent(gen)) return;
                    long handle = ensureModelLoaded();
                    if (handle == 0) return;
                    String raw = nativeTranscribe(handle, snap, snap.length, numThreads, true);
                    String text = raw != null ? raw.trim() : "";
                    if (!text.isEmpty() && !cancelled.get() && running.get() && isCurrent(gen)) {
                        mainHandler.post(() -> {
                            if (!cancelled.get() && running.get() && isCurrent(gen)) {
                                listener.onPartial(sessionId, text);
                            }
                        });
                    }
                } finally {
                    partialInFlight.set(false);
                }
            });
        }

        private void submitSegmentDecode(final float[] snap) {
            whisperExec.execute(() -> {
                if (cancelled.get() || !isCurrent(gen)) return;
                String raw = decode(snap);
                String text = raw != null ? raw.trim() : "";
                if (!text.isEmpty() && !cancelled.get() && isCurrent(gen)) {
                    mainHandler.post(() -> {
                        if (!cancelled.get() && isCurrent(gen)) {
                            listener.onSegment(sessionId, text, (float) snap.length / SAMPLE_RATE);
                        }
                    });
                }
            });
        }
    }

    private static float[] concatFrames(ArrayDeque<float[]> frames, int totalSamples) {
        float[] out = new float[totalSamples];
        int off = 0;
        for (float[] f : frames) {
            int take = Math.min(f.length, totalSamples - off);
            if (take <= 0) break;
            System.arraycopy(f, 0, out, off, take);
            off += take;
        }
        return off == totalSamples ? out : Arrays.copyOf(out, off);
    }

    private static float[] ensureCapacity(float[] buf, int needed) {
        if (needed <= buf.length) return buf;
        int next = Math.min(MAX_SEGMENT_SAMPLES, Math.max(needed, buf.length * 2));
        return Arrays.copyOf(buf, next);
    }
}
