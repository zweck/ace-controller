import AVFoundation
import Foundation
import Speech
import UIKit

/// Native iOS Voice & Haptics bridge implementing the exact JS callbacks used by ACE:
/// - `window.__aceNativeRms?.(level, id, true)` (iOS already normalizes RMS to 0...1)
/// - `window.__aceNativePartial?.(text, id)`
/// - `window.__aceNativeResult?.(text, id, errorCode)`
/// - `window.__aceNativeSpeechDone?.()`
final class VoiceBridge: NSObject, AVSpeechSynthesizerDelegate {
    private let evalJS: (String) -> Void
    private let synthesizer = AVSpeechSynthesizer()
    private let audioEngine = AVAudioEngine()
    private var recognitionRequest: SFSpeechAudioBufferRecognitionRequest?
    private var recognitionTask: SFSpeechRecognitionTask?
    private var speechRecognizer: SFSpeechRecognizer?
    private var speechRate: Float = 1.04
    private var latestTranscript = ""
    private var listening = false
    private var requestID: Int?
    private var silenceTimer: Timer?

    init(evalJS: @escaping (String) -> Void) {
        self.evalJS = evalJS
        super.init()
        self.synthesizer.delegate = self
        self.speechRecognizer = SFSpeechRecognizer(locale: Locale.current) ?? SFSpeechRecognizer(locale: Locale(identifier: "en-US"))
    }

    func setSpeechRate(_ rate: Float) {
        speechRate = max(0.5, min(2.0, rate))
    }

    func speak(_ text: String) {
        DispatchQueue.main.async { [weak self] in
            guard let self else { return }
            let trimmed = text.trimmingCharacters(in: .whitespacesAndNewlines)
            guard !trimmed.isEmpty else {
                self.evalJS("window.__aceNativeSpeechDone && window.__aceNativeSpeechDone();")
                return
            }
            self.configureAudioSession(forPlaybackOnly: !self.listening)
            if self.synthesizer.isSpeaking {
                self.synthesizer.stopSpeaking(at: .immediate)
            }
            let utterance = AVSpeechUtterance(string: trimmed)
            let voices = AVSpeechSynthesisVoice.speechVoices().filter {
                $0.gender == .female && $0.language.hasPrefix("en-")
            }
            utterance.voice = voices.first { $0.language == "en-GB" }
                ?? voices.first { $0.language == "en-US" }
                ?? voices.first
                ?? AVSpeechSynthesisVoice(language: "en-GB")
                ?? AVSpeechSynthesisVoice(language: "en-US")
            let mapped = AVSpeechUtteranceDefaultSpeechRate * self.speechRate
            utterance.rate = max(AVSpeechUtteranceMinimumSpeechRate, min(AVSpeechUtteranceMaximumSpeechRate, mapped))
            self.synthesizer.speak(utterance)
        }
    }

    func stopSpeaking() {
        DispatchQueue.main.async { [weak self] in
            self?.synthesizer.stopSpeaking(at: .immediate)
        }
    }

    func startListening(id: Int, draft: Bool) {
        DispatchQueue.main.async { [weak self] in
            guard let self else { return }
            self.finishListening(deliverTranscript: false)
            self.requestID = id
            self.requestPermissionsAndBeginListening(id: id, draft: draft)
        }
    }

    func stopListening(deliverTranscript: Bool = true) {
        DispatchQueue.main.async { [weak self] in
            self?.finishListening(deliverTranscript: deliverTranscript)
        }
    }

    func haptic(_ kind: String) {
        DispatchQueue.main.async {
            if kind == "alert" {
                let gen = UINotificationFeedbackGenerator()
                gen.prepare()
                gen.notificationOccurred(.warning)
            } else {
                let gen = UIImpactFeedbackGenerator(style: .light)
                gen.prepare()
                gen.impactOccurred()
            }
        }
    }

    func teardown() {
        DispatchQueue.main.async { [weak self] in
            self?.finishListening(deliverTranscript: false)
            self?.synthesizer.stopSpeaking(at: .immediate)
        }
    }

    private func requestPermissionsAndBeginListening(id: Int, draft: Bool) {
        SFSpeechRecognizer.requestAuthorization { [weak self] authStatus in
            DispatchQueue.main.async {
                guard let self, self.requestID == id else { return }
                guard authStatus == .authorized else {
                    self.finishListening(deliverTranscript: true, errorCode: 9)
                    return
                }
                AVAudioSession.sharedInstance().requestRecordPermission { [weak self] granted in
                    DispatchQueue.main.async {
                        guard let self, self.requestID == id else { return }
                        guard granted else {
                            self.finishListening(deliverTranscript: true, errorCode: 9)
                            return
                        }
                        self.beginAudioRecognition(id: id, draft: draft)
                    }
                }
            }
        }
    }

    private func beginAudioRecognition(id: Int, draft: Bool) {
        synthesizer.stopSpeaking(at: .immediate)

        guard let recognizer = speechRecognizer, recognizer.isAvailable else {
            finishListening(deliverTranscript: true, errorCode: 5)
            return
        }

        configureAudioSession(forPlaybackOnly: false)

        let request = SFSpeechAudioBufferRecognitionRequest()
        request.shouldReportPartialResults = true
        if draft { request.taskHint = .dictation }
        if #available(iOS 16.0, *) {
            request.addsPunctuation = true
        }
        recognitionRequest = request
        latestTranscript = ""
        listening = true

        let inputNode = audioEngine.inputNode
        let format = inputNode.outputFormat(forBus: 0)
        inputNode.removeTap(onBus: 0)
        inputNode.installTap(onBus: 0, bufferSize: 1024, format: format) { [weak self] buffer, _ in
            guard let self else { return }
            request.append(buffer)
            let rms = Self.computeNormalizedRMS(buffer)
            DispatchQueue.main.async { [weak self] in
                guard let self, self.requestID == id else { return }
                self.evalJS(String(format: "window.__aceNativeRms?.(%.3f, \(id), true);", rms))
            }
        }

        audioEngine.prepare()
        do {
            try audioEngine.start()
        } catch {
            finishListening(deliverTranscript: true, errorCode: 5)
            return
        }

        recognitionTask = recognizer.recognitionTask(with: request) { [weak self] result, error in
            DispatchQueue.main.async {
                guard let self, self.requestID == id, self.recognitionRequest === request else { return }
                if let result {
                    let text = result.bestTranscription.formattedString
                    self.latestTranscript = text
                    self.evalJS("window.__aceNativePartial?.(\(Self.jsQuote(text)), \(id));")
                    if result.isFinal {
                        self.finishListening(deliverTranscript: true)
                    } else if !draft {
                        self.armSilenceTimeout()
                    }
                } else if let error = error as NSError? {
                    // Match the Android bridge's NO_MATCH code only for silence.
                    let noSpeech = error.domain == "kAFAssistantErrorDomain" && error.code == 1110
                    self.finishListening(deliverTranscript: true, errorCode: noSpeech ? 7 : 5)
                }
            }
        }
    }

    private func armSilenceTimeout() {
        silenceTimer?.invalidate()
        silenceTimer = Timer.scheduledTimer(withTimeInterval: 1.6, repeats: false) { [weak self] _ in
            guard let self, self.listening, !self.latestTranscript.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty else {
                return
            }
            self.finishListening(deliverTranscript: true)
        }
    }

    private func finishListening(deliverTranscript: Bool, errorCode: Int = 0) {
        guard let id = requestID else { return }
        requestID = nil
        silenceTimer?.invalidate()
        silenceTimer = nil
        listening = false

        if audioEngine.isRunning {
            audioEngine.stop()
        }
        if recognitionRequest != nil { audioEngine.inputNode.removeTap(onBus: 0) }
        recognitionRequest?.endAudio()
        recognitionRequest = nil
        recognitionTask?.cancel()
        recognitionTask = nil

        if deliverTranscript {
            let final = latestTranscript.trimmingCharacters(in: .whitespacesAndNewlines)
            evalJS("window.__aceNativeResult?.(\(Self.jsQuote(final)), \(id), \(errorCode));")
        }
        latestTranscript = ""
    }

    private func configureAudioSession(forPlaybackOnly: Bool) {
        let session = AVAudioSession.sharedInstance()
        do {
            if forPlaybackOnly {
                try session.setCategory(.playback, mode: .spokenAudio, options: [.duckOthers])
            } else {
                try session.setCategory(.playAndRecord, mode: .measurement, options: [.defaultToSpeaker, .allowBluetooth])
            }
            try session.setActive(true, options: .notifyOthersOnDeactivation)
        } catch {}
    }

    private static func computeNormalizedRMS(_ buffer: AVAudioPCMBuffer) -> Float {
        guard let channelData = buffer.floatChannelData?[0] else { return 0 }
        let frameCount = Int(buffer.frameLength)
        guard frameCount > 0 else { return 0 }
        var sum: Float = 0
        for i in 0..<frameCount {
            let sample = channelData[i]
            sum += sample * sample
        }
        let rms = sqrt(sum / Float(frameCount))
        let db = 20 * log10(max(rms, 1e-6))
        return max(0, min(1, (db + 50) / 45))
    }

    private static func jsQuote(_ text: String) -> String {
        guard let data = try? JSONSerialization.data(withJSONObject: [text]),
              let raw = String(data: data, encoding: .utf8),
              raw.count >= 2 else {
            return "\"\""
        }
        return String(raw.dropFirst().dropLast())
    }

    // MARK: - AVSpeechSynthesizerDelegate

    func speechSynthesizer(_ synthesizer: AVSpeechSynthesizer, didFinish utterance: AVSpeechUtterance) {
        DispatchQueue.main.async { [weak self] in
            self?.evalJS("window.__aceNativeSpeechDone && window.__aceNativeSpeechDone();")
        }
    }

    func speechSynthesizer(_ synthesizer: AVSpeechSynthesizer, didCancel utterance: AVSpeechUtterance) {
        DispatchQueue.main.async { [weak self] in
            self?.evalJS("window.__aceNativeSpeechDone && window.__aceNativeSpeechDone();")
        }
    }
}
