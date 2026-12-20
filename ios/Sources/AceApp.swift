import SwiftUI

@main
struct AceApp: App {
    @State private var activeTarget: AceTarget? = AceTarget.parse(KeychainStore.shared.savedHost())
    @State private var sessionNonce = UUID()
    @State private var openChatCallback: ((String) -> Void)?

    var body: some Scene {
        WindowGroup {
            Group {
                if let target = activeTarget {
                    AceWebView(
                        target: target,
                        onSwitchHost: { next in
                            activeTarget = next
                            sessionNonce = UUID()
                        },
                        registerOpenChat: { handler in
                            openChatCallback = handler
                        }
                    )
                    .id(sessionNonce)
                    .ignoresSafeArea()
                } else {
                    SetupView { next in
                        activeTarget = next
                        sessionNonce = UUID()
                    }
                }
            }
            .onAppear {
                NotificationManager.shared.configure { chatId, hostID in
                    if let hostID, activeTarget?.hostID != hostID {
                        guard let host = KeychainStore.shared.savedHosts().first(where: { $0.id == hostID }),
                              let next = AceTarget.parse(host.url) else { return }
                        activeTarget = next
                        sessionNonce = UUID()
                    } else {
                        openChatCallback?(chatId)
                    }
                }
            }
            .onOpenURL { url in
                if let parsed = AceTarget.parse(url.absoluteString) {
                    activeTarget = parsed
                    sessionNonce = UUID()
                }
            }
        }
    }
}
