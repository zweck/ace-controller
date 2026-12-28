import ApplicationServices
import CoreGraphics
import CoreImage
import CoreMedia
import CoreVideo
import Foundation
import ImageIO
import ScreenCaptureKit
import UniformTypeIdentifiers

// Private stdio JSON-lines helper bundled inside ACE.app/Contents/MacOS/AceScreenHandoff.
// Never opens network sockets, never writes credentials or screenshots to disk,
// and exits immediately when stdin closes.

struct DisplayDTO: Codable {
    let id: String
    let name: String
    let width: Int
    let height: Int
    let primary: Bool
}

struct PreflightDTO: Codable {
    let screen_recording: Bool
    let accessibility: Bool
    let displays: [DisplayDTO]
}

struct RequestDTO: Decodable {
    let cmd: String
    let display: String?
    let max_width: Int?
    let max_height: Int?
    let quality: Int?
    let max_bytes: Int?
    let event: InputEventDTO?
}

struct InputEventDTO: Decodable {
    let type: String
    let x: Double?
    let y: Double?
    let button: String?
    let double: Bool?
    let dx: Int?
    let dy: Int?
    let text: String?
    let key: String?
    let ctrl: Bool?
    let alt: Bool?
    let meta: Bool?
    let shift: Bool?
}

struct FrameReplyDTO: Encodable {
    let ok: Bool
    let jpeg_base64: String
    let width: Int
    let height: Int
    let source_width: Int
    let source_height: Int
    let display: String
    let displays: [DisplayDTO]
    let hash: UInt64
}

struct DisplaysReplyDTO: Encodable {
    let ok: Bool
    let displays: [DisplayDTO]
}

struct OkReplyDTO: Encodable {
    let ok: Bool
}

struct ErrorReplyDTO: Encodable {
    let ok: Bool
    let error: String
}

func activeDisplays() -> [(cgID: CGDirectDisplayID, dto: DisplayDTO)] {
    var count: UInt32 = 0
    guard CGGetActiveDisplayList(0, nil, &count) == .success, count > 0 else {
        return []
    }
    var ids = Array(repeating: CGDirectDisplayID(0), count: Int(count))
    guard CGGetActiveDisplayList(count, &ids, &count) == .success else {
        return []
    }
    let mainID = CGMainDisplayID()
    var result: [(CGDirectDisplayID, DisplayDTO)] = []
    for (idx, id) in ids.prefix(Int(count)).enumerated() {
        let bounds = CGDisplayBounds(id)
        let w = max(1, Int(bounds.width.rounded()))
        let h = max(1, Int(bounds.height.rounded()))
        let isPrimary = id == mainID
        let label = isPrimary
            ? "Main Display (\(w)×\(h))"
            : "Display \(idx + 1) (\(w)×\(h))"
        let dto = DisplayDTO(
            id: String(id),
            name: label,
            width: w,
            height: h,
            primary: isPrimary
        )
        result.append((id, dto))
    }
    result.sort { a, b in
        if a.1.primary != b.1.primary { return a.1.primary }
        return a.0 < b.0
    }
    return result
}

func fnv1a64(_ data: Data) -> UInt64 {
    var hash: UInt64 = 0xcbf29ce484222325
    for byte in data {
        hash ^= UInt64(byte)
        hash = hash &* 0x00000100000001b3
    }
    return hash
}

func encodeJPEG(_ image: CGImage, initialQuality: Int, maxBytes: Int) -> Data? {
    var quality = max(20, min(92, initialQuality))
    while true {
        let data = NSMutableData()
        guard let dest = CGImageDestinationCreateWithData(
            data,
            UTType.jpeg.identifier as CFString,
            1,
            nil
        ) else {
            return nil
        }
        let props: [CFString: Any] = [
            kCGImageDestinationLossyCompressionQuality: Double(quality) / 100.0
        ]
        CGImageDestinationAddImage(dest, image, props as CFDictionary)
        guard CGImageDestinationFinalize(dest) else {
            return nil
        }
        let result = data as Data
        if result.count <= maxBytes || quality <= 22 {
            return result
        }
        quality = max(20, quality - 14)
    }
}

final class SingleFrameGrabber: NSObject, SCStreamOutput, @unchecked Sendable {
    private let lock = NSLock()
    private var continuation: CheckedContinuation<CGImage, Error>?
    private var buffered: Result<CGImage, Error>?
    private var completed = false
    private let ciContext = CIContext()

    func waitFrame() async throws -> CGImage {
        try await withCheckedThrowingContinuation { cont in
            self.lock.lock()
            if let existing = self.buffered {
                self.buffered = nil
                self.completed = true
                self.lock.unlock()
                cont.resume(with: existing)
                return
            }
            self.continuation = cont
            self.lock.unlock()
            DispatchQueue.global(qos: .userInitiated).asyncAfter(deadline: .now() + 4.0) {
                self.finish(.failure(NSError(
                    domain: "AceScreenHandoff",
                    code: 1,
                    userInfo: [NSLocalizedDescriptionKey: "Timed out waiting for macOS ScreenCaptureKit frame."]
                )))
            }
        }
    }

    private func finish(_ result: Result<CGImage, Error>) {
        lock.lock()
        if completed {
            lock.unlock()
            return
        }
        if let cont = continuation {
            continuation = nil
            completed = true
            lock.unlock()
            cont.resume(with: result)
            return
        }
        if buffered == nil {
            buffered = result
        }
        lock.unlock()
    }

    func stream(
        _ stream: SCStream,
        didOutputSampleBuffer sampleBuffer: CMSampleBuffer,
        of type: SCStreamOutputType
    ) {
        guard type == .screen, sampleBuffer.isValid,
              let pixelBuffer = CMSampleBufferGetImageBuffer(sampleBuffer)
        else {
            return
        }
        let ciImage = CIImage(cvPixelBuffer: pixelBuffer)
        let rect = CGRect(
            x: 0,
            y: 0,
            width: CVPixelBufferGetWidth(pixelBuffer),
            height: CVPixelBufferGetHeight(pixelBuffer)
        )
        if let cgImage = ciContext.createCGImage(ciImage, from: rect) {
            finish(.success(cgImage))
        }
    }
}

func captureDisplay(
    displayID: CGDirectDisplayID,
    maxWidth: Int,
    maxHeight: Int,
    quality: Int,
    maxBytes: Int
) async throws -> FrameReplyDTO {
    guard CGPreflightScreenCaptureAccess() else {
        throw NSError(
            domain: "AceScreenHandoff",
            code: 2,
            userInfo: [NSLocalizedDescriptionKey: "Screen Recording permission is not granted for ACE."]
        )
    }
    let content = try await SCShareableContent.excludingDesktopWindows(false, onScreenWindowsOnly: true)
    guard let scDisplay = content.displays.first(where: { $0.displayID == displayID }) ?? content.displays.first else {
        throw NSError(
            domain: "AceScreenHandoff",
            code: 3,
            userInfo: [NSLocalizedDescriptionKey: "No captureable macOS display found."]
        )
    }
    let bounds = CGDisplayBounds(scDisplay.displayID)
    let srcW = max(1, Int(bounds.width.rounded()))
    let srcH = max(1, Int(bounds.height.rounded()))
    let scale = min(1.0, min(Double(maxWidth) / Double(srcW), Double(maxHeight) / Double(srcH)))
    let outW = max(1, Int((Double(srcW) * scale).rounded()))
    let outH = max(1, Int((Double(srcH) * scale).rounded()))

    let filter = SCContentFilter(display: scDisplay, excludingWindows: [])
    let cfg = SCStreamConfiguration()
    cfg.width = outW
    cfg.height = outH
    cfg.showsCursor = true
    cfg.scalesToFit = true
    cfg.pixelFormat = kCVPixelFormatType_32BGRA

    let cgImage: CGImage
    if #available(macOS 14.0, *) {
        cgImage = try await SCScreenshotManager.captureImage(contentFilter: filter, configuration: cfg)
    } else {
        let stream = SCStream(filter: filter, configuration: cfg, delegate: nil)
        let grabber = SingleFrameGrabber()
        let queue = DispatchQueue(label: "sh.ace.handoff.capture", qos: .userInitiated)
        try stream.addStreamOutput(grabber, type: .screen, sampleHandlerQueue: queue)
        try await stream.startCapture()
        do {
            cgImage = try await grabber.waitFrame()
            try? await stream.stopCapture()
        } catch {
            try? await stream.stopCapture()
            throw error
        }
    }

    guard let jpeg = encodeJPEG(cgImage, initialQuality: quality, maxBytes: maxBytes) else {
        throw NSError(
            domain: "AceScreenHandoff",
            code: 4,
            userInfo: [NSLocalizedDescriptionKey: "Failed to encode macOS screenshot to JPEG."]
        )
    }
    let displays = activeDisplays().map(\.dto)
    return FrameReplyDTO(
        ok: true,
        jpeg_base64: jpeg.base64EncodedString(),
        width: cgImage.width,
        height: cgImage.height,
        source_width: srcW,
        source_height: srcH,
        display: String(scDisplay.displayID),
        displays: displays,
        hash: fnv1a64(jpeg)
    )
}

final class InputInjector {
    private let source = CGEventSource(stateID: .hidSystemState)
    private var heldButtons: Set<String> = []

    func point(forDisplay displayID: CGDirectDisplayID, x: Double, y: Double) -> CGPoint {
        let bounds = CGDisplayBounds(displayID)
        let nx = max(0.0, min(1.0, x))
        let ny = max(0.0, min(1.0, y))
        return CGPoint(
            x: bounds.origin.x + nx * max(0.0, bounds.width - 1.0),
            y: bounds.origin.y + ny * max(0.0, bounds.height - 1.0)
        )
    }

    private func mouseButton(_ name: String?) -> (CGMouseButton, CGEventType, CGEventType, CGEventType) {
        switch name ?? "left" {
        case "right": return (.right, .rightMouseDown, .rightMouseUp, .rightMouseDragged)
        case "middle": return (.center, .otherMouseDown, .otherMouseUp, .otherMouseDragged)
        default: return (.left, .leftMouseDown, .leftMouseUp, .leftMouseDragged)
        }
    }

    func handle(displayID: CGDirectDisplayID, event: InputEventDTO) throws {
        guard AXIsProcessTrusted() else {
            throw NSError(
                domain: "AceScreenHandoff",
                code: 5,
                userInfo: [NSLocalizedDescriptionKey: "Accessibility permission is not granted for ACE."]
            )
        }
        switch event.type {
        case "pointer_move":
            let pt = point(forDisplay: displayID, x: event.x ?? 0.5, y: event.y ?? 0.5)
            let (btn, _, _, dragType) = mouseButton(heldButtons.first)
            let evType: CGEventType = heldButtons.isEmpty ? .mouseMoved : dragType
            CGEvent(mouseEventSource: source, mouseType: evType, mouseCursorPosition: pt, mouseButton: btn)?
                .post(tap: .cghidEventTap)

        case "pointer_down":
            let pt = point(forDisplay: displayID, x: event.x ?? 0.5, y: event.y ?? 0.5)
            let key = event.button ?? "left"
            heldButtons.insert(key)
            let (btn, downType, _, _) = mouseButton(key)
            CGEvent(mouseEventSource: source, mouseType: downType, mouseCursorPosition: pt, mouseButton: btn)?
                .post(tap: .cghidEventTap)

        case "pointer_up":
            let pt = point(forDisplay: displayID, x: event.x ?? 0.5, y: event.y ?? 0.5)
            let key = event.button ?? "left"
            heldButtons.remove(key)
            let (btn, _, upType, _) = mouseButton(key)
            CGEvent(mouseEventSource: source, mouseType: upType, mouseCursorPosition: pt, mouseButton: btn)?
                .post(tap: .cghidEventTap)

        case "click":
            let pt = point(forDisplay: displayID, x: event.x ?? 0.5, y: event.y ?? 0.5)
            let (btn, downType, upType, _) = mouseButton(event.button)
            let count = (event.double ?? false) ? 2 : 1
            for tap in 1...count {
                if let down = CGEvent(mouseEventSource: source, mouseType: downType, mouseCursorPosition: pt, mouseButton: btn) {
                    down.setIntegerValueField(.mouseEventClickState, value: Int64(tap))
                    down.post(tap: .cghidEventTap)
                }
                usleep(12_000)
                if let up = CGEvent(mouseEventSource: source, mouseType: upType, mouseCursorPosition: pt, mouseButton: btn) {
                    up.setIntegerValueField(.mouseEventClickState, value: Int64(tap))
                    up.post(tap: .cghidEventTap)
                }
                if tap < count { usleep(35_000) }
            }

        case "scroll":
            let pt = point(forDisplay: displayID, x: event.x ?? 0.5, y: event.y ?? 0.5)
            CGEvent(mouseEventSource: source, mouseType: .mouseMoved, mouseCursorPosition: pt, mouseButton: .left)?
                .post(tap: .cghidEventTap)
            // macOS CGEvent scroll wheel uses positive = scroll up, inverted from web deltaY.
            let wy = Int32(max(-400, min(400, -(event.dy ?? 0))))
            let wx = Int32(max(-400, min(400, -(event.dx ?? 0))))
            if let scroll = CGEvent(
                scrollWheelEvent2Source: source,
                units: .pixel,
                wheelCount: 2,
                wheel1: wy,
                wheel2: wx,
                wheel3: 0
            ) {
                scroll.post(tap: .cghidEventTap)
            }

        case "text":
            guard let text = event.text else { return }
            for scalar in text.unicodeScalars {
                var chars = Array(String(scalar).utf16)
                if let down = CGEvent(keyboardEventSource: source, virtualKey: 0, keyDown: true),
                   let up = CGEvent(keyboardEventSource: source, virtualKey: 0, keyDown: false) {
                    down.keyboardSetUnicodeString(stringLength: chars.count, unicodeString: &chars)
                    up.keyboardSetUnicodeString(stringLength: chars.count, unicodeString: &chars)
                    down.post(tap: .cghidEventTap)
                    up.post(tap: .cghidEventTap)
                }
            }

        case "key":
            guard let keyName = event.key, let code = macVirtualKeyCode(keyName) else { return }
            var flags: CGEventFlags = []
            if event.ctrl ?? false { flags.insert(.maskControl) }
            if event.alt ?? false { flags.insert(.maskAlternate) }
            if event.meta ?? false { flags.insert(.maskCommand) }
            if event.shift ?? false { flags.insert(.maskShift) }
            if let down = CGEvent(keyboardEventSource: source, virtualKey: code, keyDown: true),
               let up = CGEvent(keyboardEventSource: source, virtualKey: code, keyDown: false) {
                down.flags = flags
                up.flags = flags
                down.post(tap: .cghidEventTap)
                up.post(tap: .cghidEventTap)
            }

        default:
            break
        }
    }

    func releaseAll(displayID: CGDirectDisplayID) {
        let pt = point(forDisplay: displayID, x: 0.5, y: 0.5)
        for key in heldButtons {
            let (btn, _, upType, _) = mouseButton(key)
            CGEvent(mouseEventSource: source, mouseType: upType, mouseCursorPosition: pt, mouseButton: btn)?
                .post(tap: .cghidEventTap)
        }
        heldButtons.removeAll()
    }
}

func macVirtualKeyCode(_ key: String) -> CGKeyCode? {
    switch key {
    case "Enter": return 0x24
    case "Tab": return 0x30
    case "Space", " ": return 0x31
    case "Backspace": return 0x33
    case "Escape": return 0x35
    case "Delete": return 0x75
    case "Home": return 0x73
    case "End": return 0x77
    case "PageUp": return 0x74
    case "PageDown": return 0x79
    case "ArrowLeft": return 0x7B
    case "ArrowRight": return 0x7C
    case "ArrowDown": return 0x7D
    case "ArrowUp": return 0x7E
    case "F1": return 0x7A
    case "F2": return 0x78
    case "F3": return 0x63
    case "F4": return 0x76
    case "F5": return 0x60
    case "F6": return 0x61
    case "F7": return 0x62
    case "F8": return 0x64
    case "F9": return 0x65
    case "F10": return 0x6D
    case "F11": return 0x67
    case "F12": return 0x6F
    case "a", "A": return 0x00
    case "s", "S": return 0x01
    case "d", "D": return 0x02
    case "f", "F": return 0x03
    case "h", "H": return 0x04
    case "g", "G": return 0x05
    case "z", "Z": return 0x06
    case "x", "X": return 0x07
    case "c", "C": return 0x08
    case "v", "V": return 0x09
    case "b", "B": return 0x0B
    case "q", "Q": return 0x0C
    case "w", "W": return 0x0D
    case "e", "E": return 0x0E
    case "r", "R": return 0x0F
    case "y", "Y": return 0x10
    case "t", "T": return 0x11
    case "1", "!": return 0x12
    case "2", "@": return 0x13
    case "3", "#": return 0x14
    case "4", "$": return 0x15
    case "6", "^": return 0x16
    case "5", "%": return 0x17
    case "=", "+": return 0x18
    case "9", "(": return 0x19
    case "7", "&": return 0x1A
    case "-", "_": return 0x1B
    case "8", "*": return 0x1C
    case "0", ")": return 0x1D
    case "]", "}": return 0x1E
    case "o", "O": return 0x1F
    case "u", "U": return 0x20
    case "[", "{": return 0x21
    case "i", "I": return 0x22
    case "p", "P": return 0x23
    case "l", "L": return 0x25
    case "j", "J": return 0x26
    case "'", "\"": return 0x27
    case "k", "K": return 0x28
    case ";", ":": return 0x29
    case "\\", "|": return 0x2A
    case ",", "<": return 0x2B
    case "/", "?": return 0x2C
    case "n", "N": return 0x2D
    case "m", "M": return 0x2E
    case ".", ">": return 0x2F
    case "`", "~": return 0x32
    default: return nil
    }
}

func writeLine<T: Encodable>(_ value: T) {
    let encoder = JSONEncoder()
    guard let data = try? encoder.encode(value) else { return }
    FileHandle.standardOutput.write(data)
    FileHandle.standardOutput.write(Data([0x0A]))
}

func resolveDisplay(_ requested: String?, current: CGDirectDisplayID) -> CGDirectDisplayID {
    let all = activeDisplays()
    if let requested, let id = UInt32(requested), all.contains(where: { $0.cgID == id }) {
        return id
    }
    if all.contains(where: { $0.cgID == current }) {
        return current
    }
    return all.first?.cgID ?? CGMainDisplayID()
}

@main
struct AceScreenHandoffMain {
    static func main() async {
        let args = CommandLine.arguments
        if args.contains("--preflight") {
            let dto = PreflightDTO(
                screen_recording: CGPreflightScreenCaptureAccess(),
                accessibility: AXIsProcessTrusted(),
                displays: activeDisplays().map(\.dto)
            )
            writeLine(dto)
            return
        }
        guard args.contains("--serve") else {
            fputs("Usage: AceScreenHandoff [--preflight|--serve]\n", stderr)
            exit(2)
        }

        let injector = InputInjector()
        var activeDisplayID = CGMainDisplayID()
        let decoder = JSONDecoder()

        while let line = readLine(strippingNewline: true) {
            if line.isEmpty { continue }
            guard let data = line.data(using: .utf8),
                  let req = try? decoder.decode(RequestDTO.self, from: data)
            else {
                writeLine(ErrorReplyDTO(ok: false, error: "Invalid helper command"))
                continue
            }
            switch req.cmd {
            case "displays":
                writeLine(DisplaysReplyDTO(ok: true, displays: activeDisplays().map(\.dto)))
            case "capture":
                activeDisplayID = resolveDisplay(req.display, current: activeDisplayID)
                do {
                    let frame = try await captureDisplay(
                        displayID: activeDisplayID,
                        maxWidth: max(160, min(2560, req.max_width ?? 1280)),
                        maxHeight: max(160, min(2560, req.max_height ?? 1280)),
                        quality: req.quality ?? 68,
                        maxBytes: max(16_384, min(1_048_576, req.max_bytes ?? 262_144))
                    )
                    writeLine(frame)
                } catch {
                    writeLine(ErrorReplyDTO(ok: false, error: error.localizedDescription))
                }
            case "input":
                activeDisplayID = resolveDisplay(req.display, current: activeDisplayID)
                guard let ev = req.event else {
                    writeLine(ErrorReplyDTO(ok: false, error: "Missing input event"))
                    continue
                }
                do {
                    try injector.handle(displayID: activeDisplayID, event: ev)
                    writeLine(OkReplyDTO(ok: true))
                } catch {
                    writeLine(ErrorReplyDTO(ok: false, error: error.localizedDescription))
                }
            case "shutdown":
                injector.releaseAll(displayID: activeDisplayID)
                writeLine(OkReplyDTO(ok: true))
                return
            default:
                writeLine(ErrorReplyDTO(ok: false, error: "Unsupported helper command"))
            }
        }
        injector.releaseAll(displayID: activeDisplayID)
    }
}
