import Foundation
import UserNotifications

/// Native iOS completion notifications (`UNUserNotificationCenter`) matching Android's
/// `postCompletionNotification` & `maybeNotifyDirectEvent` behavior.
final class NotificationManager: NSObject, UNUserNotificationCenterDelegate, @unchecked Sendable {
    static let shared = NotificationManager()

    private let lock = NSLock()
    private var pendingChatId: String = ""
    private var pendingHostID: String?
    private var openChatHandler: ((String, String?) -> Void)?

    private override init() {
        super.init()
    }

    func configure(onOpenChat: @escaping (String, String?) -> Void) {
        lock.lock()
        openChatHandler = onOpenChat
        lock.unlock()

        let center = UNUserNotificationCenter.current()
        center.delegate = self
        center.requestAuthorization(options: [.alert, .sound, .badge]) { _, _ in }
    }

    func consumePendingChat(for hostID: String) -> String {
        lock.lock()
        defer { lock.unlock() }
        guard pendingHostID == nil || pendingHostID == hostID else { return "" }
        let value = pendingChatId
        pendingChatId = ""
        pendingHostID = nil
        return value
    }

    func postCompletionNotification(heading: String, body: String, chatId: String, failed: Bool, hostID: String) {
        let content = UNMutableNotificationContent()
        let trimmedTitle = heading.trimmingCharacters(in: .whitespacesAndNewlines)
        let trimmedBody = body.trimmingCharacters(in: .whitespacesAndNewlines)
        content.title = trimmedTitle.isEmpty ? "ACE · Turn finished" : trimmedTitle
        content.body = trimmedBody.isEmpty ? "Completion action finished." : trimmedBody
        content.sound = failed ? .defaultCritical : .default
        if !chatId.isEmpty {
            content.userInfo = ["chat_id": chatId, "host_id": hostID]
            content.threadIdentifier = "ace-turn-\(hostID)-\(chatId)"
        }

        let identifier = chatId.isEmpty ? "ace-turn-\(UUID().uuidString)" : content.threadIdentifier
        let request = UNNotificationRequest(identifier: identifier, content: content, trigger: nil)
        UNUserNotificationCenter.current().add(request)
    }

    func maybeNotifyDirectEvent(_ payload: String, hostID: String) {
        let isFinished = payload.contains("\"chat_finished\"") && payload.contains("\"turn_done\":true")
        let isReminder = payload.contains("\"chat_assumed_intent_reminder\"")
        let isSubagentApproval = payload.contains("\"chat_subagent_approval_requested\"")
        guard isFinished || isReminder || isSubagentApproval,
              let data = payload.data(using: .utf8),
              let evt = try? JSONSerialization.jsonObject(with: data) as? [String: Any],
              let type = evt["type"] as? String else {
            return
        }

        let taskId = evt["task_id"] as? String ?? ""
        let chatId = evt["chat_id"] as? String ?? ""
        let destination = taskId.isEmpty ? chatId : "\(chatId)#\(taskId)"
        if type == "chat_subagent_approval_requested" {
            let prefix = "ACE · Approval needed"
            let chatTitle = (evt["chat_title"] as? String ?? "").trimmingCharacters(in: .whitespacesAndNewlines)
            let heading = chatTitle.isEmpty ? prefix : "\(prefix) · \(chatTitle)"
            let approvalTitle = (evt["title"] as? String ?? "").trimmingCharacters(in: .whitespacesAndNewlines)
            let body = approvalTitle.isEmpty
                ? "A running subagent is waiting for your approval."
                : "Subagent waiting: \(approvalTitle)"
            postCompletionNotification(heading: heading, body: body, chatId: destination, failed: false, hostID: hostID)
            return
        }
        if type == "chat_assumed_intent_reminder" {
            let mins = max(1, (evt["minutes_left"] as? Int) ?? 5)
            let prefix = "ACE · Auto-proceeding in \(mins)m"
            let title = (evt["title"] as? String ?? "").trimmingCharacters(in: .whitespacesAndNewlines)
            let heading = title.isEmpty ? prefix : "\(prefix) · \(title)"
            var summary = (evt["summary"] as? String ?? "").trimmingCharacters(in: .whitespacesAndNewlines)
            if summary.isEmpty { summary = "Agent's recommended option" }
            let body = "Recommended: \(summary) — open ACE to reply or cancel."
            postCompletionNotification(heading: heading, body: body, chatId: destination, failed: false, hostID: hostID)
            return
        }

        guard type == "chat_finished", evt["turn_done"] as? Bool == true else {
            return
        }

        let status = evt["status"] as? String ?? ""
        if status == "stopped" { return }
        let failed = status == "failed"
        let isCheck = evt["is_check"] as? Bool ?? false
        let requiresApproval = evt["requires_approval"] as? Bool ?? false
        let needsInput = evt["needs_input"] as? Bool ?? false
        let prefix = failed
            ? "ACE · Turn failed"
            : requiresApproval
                ? "ACE · Approval needed"
                : needsInput
                    ? "ACE · Input needed"
                    : isCheck ? "ACE · Check finished"
                    : (!taskId.isEmpty ? "ACE · Task finished" : "ACE · Reply ready")
        let title = (evt["title"] as? String ?? "").trimmingCharacters(in: .whitespacesAndNewlines)
        let heading = title.isEmpty ? prefix : "\(prefix) · \(title)"
        var summary = (evt["summary"] as? String ?? "").trimmingCharacters(in: .whitespacesAndNewlines)
        if summary.isEmpty {
            summary = failed ? "Turn failed — open ACE for details." : "Completion action finished."
        }
        postCompletionNotification(heading: heading, body: summary, chatId: destination, failed: failed, hostID: hostID)
    }

    // Show completion banners even while ACE is in the foreground (e.g., looking at another chat).
    func userNotificationCenter(
        _ center: UNUserNotificationCenter,
        willPresent notification: UNNotification,
        withCompletionHandler completionHandler: @escaping (UNNotificationPresentationOptions) -> Void
    ) {
        completionHandler([.banner, .sound, .list])
    }

    func userNotificationCenter(
        _ center: UNUserNotificationCenter,
        didReceive response: UNNotificationResponse,
        withCompletionHandler completionHandler: @escaping () -> Void
    ) {
        if let chatId = response.notification.request.content.userInfo["chat_id"] as? String,
           !chatId.isEmpty {
            let hostID = response.notification.request.content.userInfo["host_id"] as? String
            lock.lock()
            pendingChatId = chatId
            pendingHostID = hostID
            let handler = openChatHandler
            lock.unlock()
            DispatchQueue.main.async {
                handler?(chatId, hostID)
            }
        }
        completionHandler()
    }
}
