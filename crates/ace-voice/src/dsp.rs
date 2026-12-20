use std::f32::consts::PI;

/// Compact acoustic telemetry computed from an incoming/outgoing PCM frame.
#[derive(Debug, Clone, Copy)]
pub struct AudioFrameMetrics {
    pub rms: f32,
    pub peak: f32,
    pub speech_detected: bool,
    pub spectrum: [f32; 16],
}

/// Lightweight, allocation-free Voice Activity Detector + 16-band Goertzel spectral analyzer.
/// Extracts 16 logarithmic frequency bands (85 Hz .. 7.2 kHz) to drive the Prism UI's 16 vertical louvers.
pub struct VoiceActivityDetector {
    sample_rate: f32,
    noise_floor: f32,
    sensitivity: f32,
    hangover_frames: u32,
    active_hangover: u32,
    band_freqs: [f32; 16],
}

impl VoiceActivityDetector {
    pub fn new(sample_rate: u32, sensitivity: f32) -> Self {
        // 16 logarithmically spaced center frequencies covering vocal fundamentals + formants
        let band_freqs = [
            95.0, 130.0, 180.0, 245.0, 330.0, 440.0, 590.0, 780.0, 1040.0, 1380.0, 1820.0, 2400.0,
            3150.0, 4100.0, 5400.0, 7000.0,
        ];
        Self {
            sample_rate: sample_rate as f32,
            noise_floor: 0.012,
            sensitivity: sensitivity.clamp(0.1, 1.0),
            hangover_frames: 8,
            active_hangover: 0,
            band_freqs,
        }
    }

    pub fn set_sensitivity(&mut self, sensitivity: f32) {
        self.sensitivity = sensitivity.clamp(0.1, 1.0);
    }

    /// Analyze a slice of mono f32 samples (-1.0..=1.0) with zero heap allocations.
    pub fn analyze_f32(&mut self, samples: &[f32]) -> AudioFrameMetrics {
        if samples.is_empty() {
            return AudioFrameMetrics {
                rms: 0.0,
                peak: 0.0,
                speech_detected: false,
                spectrum: [0.0; 16],
            };
        }

        let mut sum_sq = 0.0f32;
        let mut peak = 0.0f32;
        let mut zcr_count = 0usize;
        let mut prev = samples[0];

        for &s in samples {
            let a = s.abs();
            if a > peak {
                peak = a;
            }
            sum_sq += s * s;
            if (prev >= 0.0 && s < 0.0) || (prev < 0.0 && s >= 0.0) {
                zcr_count += 1;
            }
            prev = s;
        }

        let rms = (sum_sq / samples.len() as f32).sqrt();
        let zcr = zcr_count as f32 / samples.len() as f32;

        // Adaptive noise floor tracking when signal is quiet
        let threshold = (self.noise_floor * (3.2 - self.sensitivity * 1.8)).max(0.015);
        let energy_speech = rms > threshold && zcr < 0.45;

        if energy_speech {
            self.active_hangover = self.hangover_frames;
        } else {
            self.noise_floor = self.noise_floor * 0.96 + rms * 0.04;
            self.active_hangover = self.active_hangover.saturating_sub(1);
        }

        let speech_detected = self.active_hangover > 0;
        let spectrum = self.compute_16_bands(samples);

        AudioFrameMetrics {
            rms: rms.min(1.0),
            peak: peak.min(1.0),
            speech_detected,
            spectrum,
        }
    }

    /// Analyze little-endian signed 16-bit PCM bytes directly.
    pub fn analyze_pcm16_le(&mut self, bytes: &[u8]) -> AudioFrameMetrics {
        let mut buf = [0.0f32; 512];
        let count = (bytes.len() / 2).min(buf.len());
        for i in 0..count {
            let raw = i16::from_le_bytes([bytes[i * 2], bytes[i * 2 + 1]]);
            buf[i] = raw as f32 / 32768.0;
        }
        self.analyze_f32(&buf[..count])
    }

    fn compute_16_bands(&self, samples: &[f32]) -> [f32; 16] {
        let mut out = [0.0f32; 16];
        let n = samples.len() as f32;
        if n < 8.0 {
            return out;
        }

        for (idx, &freq) in self.band_freqs.iter().enumerate() {
            // Goertzel filter for a single target frequency
            let omega = 2.0 * PI * freq / self.sample_rate;
            let coeff = 2.0 * omega.cos();
            let mut q0;
            let mut q1 = 0.0f32;
            let mut q2 = 0.0f32;

            for &x in samples {
                q0 = coeff * q1 - q2 + x;
                q2 = q1;
                q1 = q0;
            }
            let power = (q1 * q1 + q2 * q2 - q1 * q2 * coeff).max(0.0);
            let mag = (power.sqrt() / (n * 0.35)).clamp(0.0, 1.0);
            // Perceptual compression so subtle voice harmonics still glow on the prism
            out[idx] = mag.powf(0.65);
        }
        out
    }
}

/// Encodes mono f32 samples (-1.0..=1.0) into a standard 16-bit PCM WAV container.
pub fn encode_wav_pcm16(samples: &[f32], sample_rate: u32) -> Vec<u8> {
    let data_bytes = (samples.len() * 2) as u32;
    let file_size = 36 + data_bytes;
    let mut wav = Vec::with_capacity(44 + data_bytes as usize);

    wav.extend_from_slice(b"RIFF");
    wav.extend_from_slice(&file_size.to_le_bytes());
    wav.extend_from_slice(b"WAVE");
    wav.extend_from_slice(b"fmt ");
    wav.extend_from_slice(&16u32.to_le_bytes()); // PCM chunk size
    wav.extend_from_slice(&1u16.to_le_bytes()); // PCM format
    wav.extend_from_slice(&1u16.to_le_bytes()); // Mono
    wav.extend_from_slice(&sample_rate.to_le_bytes());
    wav.extend_from_slice(&(sample_rate * 2).to_le_bytes()); // Byte rate
    wav.extend_from_slice(&2u16.to_le_bytes()); // Block align
    wav.extend_from_slice(&16u16.to_le_bytes()); // Bits per sample
    wav.extend_from_slice(b"data");
    wav.extend_from_slice(&data_bytes.to_le_bytes());

    for &s in samples {
        let clamped = (s.clamp(-1.0, 1.0) * 32767.0) as i16;
        wav.extend_from_slice(&clamped.to_le_bytes());
    }
    wav
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn vad_detects_440hz_tone_and_peaks_matching_band() {
        let mut vad = VoiceActivityDetector::new(16_000, 0.7);
        let samples: Vec<f32> = (0..512)
            .map(|i| (2.0 * PI * 440.0 * (i as f32) / 16_000.0).sin() * 0.5)
            .collect();
        let metrics = vad.analyze_f32(&samples);
        assert!(metrics.speech_detected);
        assert!(metrics.rms > 0.3);
        // Band index 5 is 440 Hz
        assert!(metrics.spectrum[5] > 0.5);
    }

    #[test]
    fn wav_header_is_valid() {
        let wav = encode_wav_pcm16(&[0.0, 0.25, -0.25, 0.0], 24_000);
        assert_eq!(&wav[0..4], b"RIFF");
        assert_eq!(&wav[8..12], b"WAVE");
        assert_eq!(wav.len(), 44 + 8);
    }
}
