#include <jni.h>
#include <android/asset_manager.h>
#include <android/asset_manager_jni.h>
#include <android/log.h>

#include "whisper.h"
#include "ggml.h"

#include <algorithm>
#include <atomic>
#include <cctype>
#include <cmath>
#include <cstdint>
#include <string>

#define ACE_LOG_TAG "AceWhisper"
#define LOGI(...) __android_log_print(ANDROID_LOG_INFO, ACE_LOG_TAG, __VA_ARGS__)
#define LOGW(...) __android_log_print(ANDROID_LOG_WARN, ACE_LOG_TAG, __VA_ARGS__)

namespace {

struct AceWhisperHandle {
    whisper_context * ctx = nullptr;
    std::atomic<bool> abort_flag{false};
};

void error_only_log(enum ggml_log_level level, const char * text, void * /*user_data*/) {
    if (level == GGML_LOG_LEVEL_ERROR && text != nullptr) {
        LOGW("%s", text);
    }
}

bool has_audio_energy(const float * samples, int n_samples) {
    if (samples == nullptr || n_samples <= 0) {
        return false;
    }
    float peak = 0.0f;
    double sum_sq = 0.0;
    for (int i = 0; i < n_samples; ++i) {
        const float v = samples[i];
        const float av = v < 0.0f ? -v : v;
        if (av > peak) {
            peak = av;
        }
        sum_sq += static_cast<double>(v) * static_cast<double>(v);
    }
    const double rms = std::sqrt(sum_sq / static_cast<double>(n_samples));
    return peak >= 0.008f && rms >= 0.0015;
}

bool abort_callback(void * user_data) {
    auto * flag = static_cast<std::atomic<bool> *>(user_data);
    return flag != nullptr && flag->load(std::memory_order_relaxed);
}

size_t asset_read(void * ctx, void * output, size_t read_size) {
    int n = AAsset_read(static_cast<AAsset *>(ctx), output, read_size);
    return n > 0 ? static_cast<size_t>(n) : 0;
}

bool asset_eof(void * ctx) {
    return AAsset_getRemainingLength64(static_cast<AAsset *>(ctx)) <= 0;
}

void asset_close(void * ctx) {
    AAsset_close(static_cast<AAsset *>(ctx));
}

std::string trim_whitespace(const std::string & input) {
    size_t start = 0;
    while (start < input.size() && std::isspace(static_cast<unsigned char>(input[start]))) {
        ++start;
    }
    size_t end = input.size();
    while (end > start && std::isspace(static_cast<unsigned char>(input[end - 1]))) {
        --end;
    }
    return input.substr(start, end - start);
}

bool is_non_speech_artifact(const std::string & raw) {
    std::string lower;
    lower.reserve(raw.size());
    for (unsigned char c : raw) {
        lower.push_back(static_cast<char>(std::tolower(c)));
    }
    static const char * const kArtifacts[] = {
        "[blank_audio]",
        "(blank audio)",
        "[silence]",
        "(silence)",
        "[no_speech]",
        "[inaudible]",
        "(inaudible)",
        "[music]",
        "(music)",
        "[applause]",
        "(applause)",
        "[laughter]",
        "(laughter)",
        "(sighs)",
        "(sigh)",
        "(clicking)",
        "(beeping)",
        "(buzzing)",
        "(coughing)",
        "(breathing)",
        "(speaking in foreign language)",
        "[speaking in foreign language]",
        "...",
    };
    for (const char * item : kArtifacts) {
        if (lower == item) {
            return true;
        }
    }
    return false;
}

std::string collect_transcript(whisper_context * ctx) {
    const int n_segments = whisper_full_n_segments(ctx);
    std::string out;
    for (int i = 0; i < n_segments; ++i) {
        const float no_speech = whisper_full_get_segment_no_speech_prob(ctx, i);
        if (no_speech > 0.78f) {
            continue;
        }
        const char * seg_raw = whisper_full_get_segment_text(ctx, i);
        if (!seg_raw) {
            continue;
        }
        std::string seg = trim_whitespace(seg_raw);
        if (seg.empty() || is_non_speech_artifact(seg)) {
            continue;
        }
        if (!out.empty()) {
            out.push_back(' ');
        }
        out += seg;
    }
    return trim_whitespace(out);
}

} // namespace

extern "C" {

JNIEXPORT jlong JNICALL
Java_sh_ace_controller_WhisperRecognizer_nativeInitFromAsset(
    JNIEnv * env,
    jclass /*clazz*/,
    jobject assetManager,
    jstring assetPathStr
) {
    whisper_log_set(error_only_log, nullptr);
    ggml_log_set(error_only_log, nullptr);

    if (assetManager == nullptr || assetPathStr == nullptr) {
        return 0;
    }

    AAssetManager * mgr = AAssetManager_fromJava(env, assetManager);
    if (mgr == nullptr) {
        LOGW("Failed to obtain AAssetManager");
        return 0;
    }

    const char * asset_path = env->GetStringUTFChars(assetPathStr, nullptr);
    if (asset_path == nullptr) {
        return 0;
    }

    AAsset * asset = AAssetManager_open(mgr, asset_path, AASSET_MODE_STREAMING);
    env->ReleaseStringUTFChars(assetPathStr, asset_path);
    if (asset == nullptr) {
        LOGW("Whisper asset not found in APK");
        return 0;
    }

    whisper_model_loader loader = {};
    loader.context = asset;
    loader.read    = &asset_read;
    loader.eof     = &asset_eof;
    loader.close   = &asset_close;

    whisper_context_params cparams = whisper_context_default_params();
    cparams.use_gpu = false;
    cparams.flash_attn = true;

    whisper_context * ctx = whisper_init_with_params(&loader, cparams);
    if (ctx == nullptr) {
        LOGW("whisper_init_with_params failed");
        return 0;
    }

    auto * handle = new AceWhisperHandle();
    handle->ctx = ctx;
    LOGI("Loaded bundled Whisper model (%s)", whisper_version());
    return reinterpret_cast<jlong>(handle);
}

JNIEXPORT void JNICALL
Java_sh_ace_controller_WhisperRecognizer_nativeFree(
    JNIEnv * /*env*/,
    jclass /*clazz*/,
    jlong handlePtr
) {
    auto * handle = reinterpret_cast<AceWhisperHandle *>(handlePtr);
    if (handle == nullptr) {
        return;
    }
    if (handle->ctx != nullptr) {
        whisper_free(handle->ctx);
        handle->ctx = nullptr;
    }
    delete handle;
}

JNIEXPORT void JNICALL
Java_sh_ace_controller_WhisperRecognizer_nativeAbort(
    JNIEnv * /*env*/,
    jclass /*clazz*/,
    jlong handlePtr
) {
    auto * handle = reinterpret_cast<AceWhisperHandle *>(handlePtr);
    if (handle != nullptr) {
        handle->abort_flag.store(true, std::memory_order_relaxed);
    }
}

JNIEXPORT jstring JNICALL
Java_sh_ace_controller_WhisperRecognizer_nativeTranscribe(
    JNIEnv * env,
    jclass /*clazz*/,
    jlong handlePtr,
    jfloatArray audioData,
    jint sampleCount,
    jint numThreads,
    jboolean singleSegment
) {
    auto * handle = reinterpret_cast<AceWhisperHandle *>(handlePtr);
    if (handle == nullptr || handle->ctx == nullptr || audioData == nullptr || sampleCount <= 0) {
        return env->NewStringUTF("");
    }

    handle->abort_flag.store(false, std::memory_order_relaxed);

    const jsize arr_len = env->GetArrayLength(audioData);
    const int n_samples = sampleCount < arr_len ? sampleCount : arr_len;
    if (n_samples <= 0) {
        return env->NewStringUTF("");
    }

    jfloat * samples = env->GetFloatArrayElements(audioData, nullptr);
    if (samples == nullptr) {
        return env->NewStringUTF("");
    }
    if (!has_audio_energy(samples, n_samples)) {
        env->ReleaseFloatArrayElements(audioData, samples, JNI_ABORT);
        return env->NewStringUTF("");
    }

    whisper_full_params params = whisper_full_default_params(WHISPER_SAMPLING_GREEDY);
    params.n_threads        = numThreads > 0 ? numThreads : 4;
    params.translate        = false;
    params.language         = "en";
    params.no_context       = true;
    params.no_timestamps    = true;
    params.single_segment   = (singleSegment == JNI_TRUE);
    params.print_special    = false;
    params.print_progress   = false;
    params.print_realtime   = false;
    params.print_timestamps = false;
    params.suppress_blank   = true;
    params.suppress_nst     = true;
    params.temperature      = 0.0f;
    params.temperature_inc  = 0.2f;
    params.no_speech_thold  = 0.6f;
    params.greedy.best_of   = 1;
    const int needed_frames = ((n_samples + 319) / 320) + 100;
    const int padded_ctx = ((needed_frames + 63) / 64) * 64;
    if (padded_ctx > 0 && padded_ctx < 1500) {
        params.audio_ctx = std::max(256, padded_ctx);
    }
    params.abort_callback           = &abort_callback;
    params.abort_callback_user_data = &handle->abort_flag;

    const int rc = whisper_full(handle->ctx, params, samples, n_samples);
    env->ReleaseFloatArrayElements(audioData, samples, JNI_ABORT);

    if (rc != 0 || handle->abort_flag.load(std::memory_order_relaxed)) {
        return env->NewStringUTF("");
    }

    std::string text = collect_transcript(handle->ctx);
    return env->NewStringUTF(text.c_str());
}

JNIEXPORT jstring JNICALL
Java_sh_ace_controller_WhisperRecognizer_nativeVersion(
    JNIEnv * env,
    jclass /*clazz*/
) {
    return env->NewStringUTF(whisper_version());
}

} // extern "C"
