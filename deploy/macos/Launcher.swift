import AppKit

// The menu owns one foreground host. Never stop a host started elsewhere.
@main
@MainActor
final class Launcher: NSObject, NSApplicationDelegate {
    private let host = Process()
    private var item: NSStatusItem!
    private var dashboard: URL!
    private var quitting = false

    static func main() {
        let app = NSApplication.shared
        let launcher = Launcher()
        app.delegate = launcher
        withExtendedLifetime(launcher) { app.run() }
    }

    func applicationDidFinishLaunching(_ notification: Notification) {
        var env = ProcessInfo.processInfo.environment
        guard let port = UInt16(env["ACE_PORT"] ?? "7070"), port > 0 else {
            fail("Choose an ACE_PORT between 1 and 65535.")
            return
        }
        dashboard = URL(string: "http://127.0.0.1:\(port)/")!
        let home = FileManager.default.homeDirectoryForCurrentUser
        // Finder's PATH usually lacks Homebrew and user-installed agent CLIs.
        let paths = [home.path + "/.local/bin", home.path + "/.cargo/bin",
                     "/opt/homebrew/bin", "/usr/local/bin", env["PATH"] ?? "/usr/bin:/bin"]
        env["PATH"] = paths.joined(separator: ":")
        host.environment = env
        host.currentDirectoryURL = home
        host.executableURL = Bundle.main.executableURL!.deletingLastPathComponent().appendingPathComponent("ace")
        host.arguments = ["daemon", "--host", "127.0.0.1", "--port", String(port), "--no-qr",
                          "--workspace", env["ACE_WORKSPACE"] ?? home.path]
        host.terminationHandler = { _ in
            DispatchQueue.main.async {
                if !self.quitting {
                    self.fail("The host stopped. Check whether port \(port) is in use. Run Start-ACE.command from the extracted archive in Terminal for details.")
                }
            }
        }
        do {
            try host.run()
        } catch {
            fail(error.localizedDescription)
            return
        }

        item = NSStatusBar.system.statusItem(withLength: NSStatusItem.variableLength)
        item.button?.title = "ACE"
        let menu = NSMenu()
        menu.addItem(withTitle: "Open ACE", action: #selector(openDashboard), keyEquivalent: "o").target = self
        menu.addItem(.separator())
        menu.addItem(withTitle: "Quit ACE and stop host", action: #selector(NSApplication.terminate(_:)), keyEquivalent: "q")
        item.menu = menu
        waitForHost(attempts: 60)
    }

    private func waitForHost(attempts: Int) {
        guard host.isRunning, !quitting else { return }
        let request = URLRequest(url: dashboard.appendingPathComponent("api/health"),
                                 cachePolicy: .reloadIgnoringLocalCacheData, timeoutInterval: 1)
        URLSession.shared.dataTask(with: request) { _, response, _ in
            let ready = (response as? HTTPURLResponse)?.statusCode == 200
            DispatchQueue.main.asyncAfter(deadline: .now() + 0.25) {
                guard self.host.isRunning, !self.quitting else { return }
                if ready {
                    self.openDashboard()
                } else if attempts > 1 {
                    self.waitForHost(attempts: attempts - 1)
                } else {
                    self.fail("The host did not become ready at \(self.dashboard.absoluteString).")
                }
            }
        }.resume()
    }

    @objc private func openDashboard() {
        NSWorkspace.shared.open(dashboard)
    }

    private func fail(_ reason: String) {
        quitting = true
        let alert = NSAlert()
        alert.messageText = "ACE host unavailable"
        alert.informativeText = reason
        alert.runModal()
        NSApp.terminate(nil)
    }

    func applicationWillTerminate(_ notification: Notification) {
        quitting = true
        if host.isRunning { host.terminate() }
    }
}
