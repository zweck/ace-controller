#include "whisper.h"
#include "ggml.h"

#include <algorithm>
#include <cctype>
#include <cmath>
#include <cstddef>
#include <cstdint>
#include <cstdio>
#include <string>

namespace {

whisper_context * g_ctx = nullptr;
std::string g_last_text;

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

void error_only_log(enum ggml_log_level level, const char * text, void * /*user_data*/) {
    if (level == GGML_LOG_LEVEL_ERROR && text != nullptr) {
        std::fputs(text, stderr);
    }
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

int ace_whisper_init(const uint8_t * model_buf, size_t model_len) {
    whisper_log_set(error_only_log, nullptr);
    ggml_log_set(error_only_log, nullptr);

    if (g_ctx != nullptr) {
        whisper_free(g_ctx);
        g_ctx = nullptr;
    }
    g_last_text.clear();

    if (model_buf == nullptr || model_len == 0) {
        return 0;
    }

    whisper_context_params cparams = whisper_context_default_params();
    cparams.use_gpu = false;
    cparams.flash_attn = true;

    g_ctx = whisper_init_from_buffer_with_params(
        const_cast<uint8_t *>(model_buf),
        model_len,
        cparams
    );
    return g_ctx != nullptr ? 1 : 0;
}

void ace_whisper_free(void) {
    if (g_ctx != nullptr) {
        whisper_free(g_ctx);
        g_ctx = nullptr;
    }
    g_last_text.clear();
}

int ace_whisper_transcribe(
    const float * samples,
    int n_samples,
    const char * initial_prompt,
    int single_segment
) {
    g_last_text.clear();
    if (g_ctx == nullptr || samples == nullptr || n_samples <= 0) {
        return -1;
    }
    if (!has_audio_energy(samples, n_samples)) {
        return 0;
    }

    whisper_full_params params = whisper_full_default_params(WHISPER_SAMPLING_GREEDY);
    params.n_threads        = 1;
    params.translate        = false;
    params.language         = "en";
    params.no_context       = true;
    params.no_timestamps    = true;
    params.single_segment   = (single_segment != 0);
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
    // Cap encoder context for short utterances (with generous +2s padding) so
    // brief voice commands decode in ~1s on single-threaded WASM instead of
    // encoding 28 seconds of trailing silence.
    const int needed_frames = ((n_samples + 319) / 320) + 100;
    const int padded_ctx = ((needed_frames + 63) / 64) * 64;
    if (padded_ctx > 0 && padded_ctx < 1500) {
        params.audio_ctx = std::max(256, padded_ctx);
    }
    if (initial_prompt != nullptr && initial_prompt[0] != '\0') {
        params.initial_prompt = initial_prompt;
    }

    const int rc = whisper_full(g_ctx, params, samples, n_samples);
    if (rc != 0) {
        return rc;
    }

    g_last_text = collect_transcript(g_ctx);
    return 0;
}

const char * ace_whisper_last_text(void) {
    return g_last_text.c_str();
}

const char * ace_whisper_version(void) {
    return whisper_version();
}

} // extern "C"
