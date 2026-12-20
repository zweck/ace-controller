use ace_protocol::ComputeBackend;
use anyhow::Result;
use async_trait::async_trait;
use serde::Serialize;

#[derive(Debug, Clone)]
pub struct TtsRequest {
    pub text: String,
    pub voice: String,
    pub speed: f32,
}

#[derive(Debug, Clone)]
pub struct SynthesisOutput {
    pub wav_bytes: Vec<u8>,
    pub sample_rate: u32,
    pub engine_used: String,
}

#[async_trait]
pub trait TtsBackend: Send + Sync {
    fn name(&self) -> &str;
    fn backend(&self) -> ComputeBackend;
    async fn synthesize(&self, req: &TtsRequest) -> Result<SynthesisOutput>;
}

/// Connects to any local Qwen3-TTS (`qwen3_tts_rs` / `any-tts` / `vllm-omni`),
/// Kokoro FastAPI, or OpenAI-compatible `/v1/audio/speech` server.
/// Works seamlessly across CUDA, Metal, Vulkan, and CPU inference runtimes.
pub struct OpenAiCompatTts {
    endpoint: String,
    model: String,
    api_key: Option<String>,
    backend: ComputeBackend,
    client: reqwest::Client,
}

#[derive(Serialize)]
struct SpeechPayload<'a> {
    model: &'a str,
    input: &'a str,
    voice: &'a str,
    response_format: &'a str,
    speed: f32,
}

impl OpenAiCompatTts {
    pub fn new(
        endpoint: String,
        model: String,
        api_key: Option<String>,
        backend: ComputeBackend,
    ) -> Self {
        let client = reqwest::Client::builder()
            .timeout(std::time::Duration::from_secs(20))
            .build()
            .unwrap_or_default();
        Self {
            endpoint: endpoint.trim_end_matches('/').to_string(),
            model,
            api_key,
            backend,
            client,
        }
    }
}

#[async_trait]
impl TtsBackend for OpenAiCompatTts {
    fn name(&self) -> &str {
        &self.model
    }

    fn backend(&self) -> ComputeBackend {
        self.backend
    }

    async fn synthesize(&self, req: &TtsRequest) -> Result<SynthesisOutput> {
        let url = if self.endpoint.ends_with("/audio/speech") {
            self.endpoint.clone()
        } else {
            format!("{}/v1/audio/speech", self.endpoint)
        };

        let mut builder = self.client.post(&url).json(&SpeechPayload {
            model: &self.model,
            input: &req.text,
            voice: &req.voice,
            response_format: "wav",
            speed: req.speed,
        });

        if let Some(key) = &self.api_key {
            builder = builder.bearer_auth(key);
        }

        let resp = builder.send().await?.error_for_status()?;
        let wav_bytes = resp.bytes().await?.to_vec();

        Ok(SynthesisOutput {
            wav_bytes,
            sample_rate: 24_000,
            engine_used: self.model.clone(),
        })
    }
}
