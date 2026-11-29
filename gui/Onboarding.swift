// Onboarding.swift — first-run setup window: service registration
// (SMAppService LaunchAgent + LaunchDaemon) and TCC permissions
// (Accessibility / Input Monitoring) with consent prompts + deep links.

import AppKit
import ServiceManagement

final class OnboardingController: NSObject {
    // SMAppService.agent(plistName:)/daemon(plistName:) resolve their argument
    // as the *file name* inside the bundle's Contents/Library/LaunchAgents|
    // LaunchDaemons directory — the .plist extension is part of the name
    // (Apple's docs: "must correspond to a property list in" that directory;
    // every production caller, e.g. Karabiner-Elements / Firezone, passes
    // "label.plist"). Hence the extension is included here and devHints below
    // interpolates these constants without appending.
    static let agentPlist  = "com.gabrielebaldassarre.override-hub.agent.plist"
    static let daemonPlist = "com.gabrielebaldassarre.override-hub.daemon.plist"

    // weak: the AppDelegate owns this controller — a strong ref would be a
    // retain cycle.
    private weak var delegate: AppDelegate?
    private var window: NSWindow?

    private var agentStatus: NSTextField!
    private var daemonStatus: NSTextField!
    private var accStatus: NSTextField!
    private var inputStatus: NSTextField!
    private var errorArea: NSTextField!
    private var approvalBtn: NSButton!

    init(appDelegate: AppDelegate) { self.delegate = appDelegate }

    private static let devHints = """
        Registration is reserved for the signed production path. For unsigned \
        development builds, run `make install` and use the separate development \
        daemon plist and label manually:
        \u{00A0}
        Agent (per-user):
        \u{00A0} launchctl bootstrap gui/$UID /Applications/HagibisMapping.app/Contents/Library/LaunchAgents/\(agentPlist)
        Development daemon (root; label `com.gabrielebaldassarre.override-hub.daemon.dev`):
        \u{00A0} sudo mkdir -p /var/log/override-hub
        \u{00A0} make daemon-bootstrap-dev
        \u{00A0} # uses /Applications/HagibisMapping.app/Contents/Library/LaunchDaemons/com.gabrielebaldassarre.override-hub.daemon.dev.plist
        \u{00A0} make daemon-status-dev
        \u{00A0} # production signing and normal daemon registration remain deferred
        """

    // MARK: Window

    func show() {
        if window == nil { build() }
        refreshServices()
        delegate?.refreshTcc()
        NSApp.setActivationPolicy(.regular)
        window?.makeKeyAndOrderFront(nil)
        NSApp.activate(ignoringOtherApps: true)
    }

    @objc private func close() { window?.orderOut(nil) }

    private func label(_ text: String, _ x: CGFloat, _ y: CGFloat, _ w: CGFloat, size: CGFloat = 12,
                       weight: NSFont.Weight = .regular, color: NSColor = .labelColor) -> NSTextField {
        let f = NSTextField(labelWithString: text)
        f.font = .systemFont(ofSize: size, weight: weight)
        f.textColor = color
        f.frame = NSRect(x: x, y: y, width: w, height: 16)
        return f
    }

    private func button(_ title: String, _ action: Selector, _ x: CGFloat, _ y: CGFloat, _ w: CGFloat) -> NSButton {
        let b = NSButton(title: title, target: self, action: action)
        b.bezelStyle = .rounded; b.controlSize = .small
        b.frame = NSRect(x: x, y: y, width: w, height: 24)
        return b
    }

    @discardableResult
    private func row(_ cv: NSView, title: String, status: NSTextField, y: CGFloat,
                     buttons: [NSButton]) -> CGFloat {
        cv.addSubview(label(title, 20, y, 200))
        status.frame = NSRect(x: 225, y: y, width: 150, height: 16)
        cv.addSubview(status)
        var bx: CGFloat = 380
        for b in buttons { b.frame.origin = NSPoint(x: bx, y: y - 4); cv.addSubview(b); bx += b.frame.width + 6 }
        return y - 34
    }

    private func build() {
        let winW: CGFloat = 540, winH: CGFloat = 430
        let w = NSWindow(contentRect: NSRect(x: 0, y: 0, width: winW, height: winH),
                         styleMask: [.titled, .closable], backing: .buffered, defer: false)
        w.title = "Hagibis Mapping — Setup"
        w.center(); w.isReleasedWhenClosed = false
        guard let cv = w.contentView else { return }

        var y = winH - 36
        cv.addSubview(label("Background services", 20, y, 300, size: 13, weight: .semibold)); y -= 26
        agentStatus = label("—", 0, 0, 150, color: .secondaryLabelColor)
        daemonStatus = label("—", 0, 0, 150, color: .secondaryLabelColor)
        y = row(cv, title: "Agent (per-user session)", status: agentStatus, y: y,
                buttons: [button("Register", #selector(registerAgent), 0, 0, 85), button("Retry", #selector(refreshServices), 0, 0, 60)])
        y = row(cv, title: "Daemon (root)", status: daemonStatus, y: y,
                buttons: [button("Register", #selector(registerDaemon), 0, 0, 85), button("Retry", #selector(refreshServices), 0, 0, 60)])
        approvalBtn = button("Open Login Items in System Settings…", #selector(openLoginItems), 225, y + 4, 260)
        approvalBtn.isHidden = true
        cv.addSubview(approvalBtn); y -= 30

        cv.addSubview(label("Permissions (TCC)", 20, y, 300, size: 13, weight: .semibold)); y -= 26
        accStatus = label("—", 0, 0, 150, color: .secondaryLabelColor)
        inputStatus = label("—", 0, 0, 150, color: .secondaryLabelColor)
        y = row(cv, title: "Accessibility (inject)", status: accStatus, y: y,
                buttons: [button("Prompt…", #selector(promptAccessibility), 0, 0, 75),
                          button("Settings…", #selector(openAccessibilitySettings), 0, 0, 80)])
        y = row(cv, title: "Input Monitoring (taps)", status: inputStatus, y: y,
                buttons: [button("Prompt…", #selector(promptInputMonitoring), 0, 0, 75),
                          button("Settings…", #selector(openInputMonitoringSettings), 0, 0, 80)])

        errorArea = NSTextField(wrappingLabelWithString: "")
        errorArea.font = .systemFont(ofSize: 11); errorArea.textColor = .systemRed
        errorArea.frame = NSRect(x: 20, y: y - 20, width: winW - 40, height: 20)
        errorArea.isHidden = true
        cv.addSubview(errorArea); y -= 26

        let hints = NSTextField(wrappingLabelWithString: Self.devHints)
        hints.font = .monospacedSystemFont(ofSize: 10, weight: .regular)
        hints.isSelectable = true
        hints.drawsBackground = true; hints.backgroundColor = NSColor(white: 0.5, alpha: 0.12)
        hints.frame = NSRect(x: 20, y: 44, width: winW - 40, height: max(y - 52, 100))
        cv.addSubview(hints)

        let ok = NSButton(title: "Done", target: self, action: #selector(close))
        ok.bezelStyle = .rounded; ok.frame = NSRect(x: winW - 100, y: 10, width: 80, height: 28)
        cv.addSubview(ok)
        window = w
    }

    // MARK: Service statuses

    private static func describe(_ status: SMAppService.Status) -> String {
        switch status {
        case .notRegistered:    return "Not registered"
        case .enabled:          return "Enabled ✓"
        case .requiresApproval: return "Needs approval"
        case .notFound:         return "Not found in app bundle"
        @unknown default:       return "Unknown (\(status.rawValue))"
        }
    }

    @objc func refreshServices() {
        guard Self.isInstalledBundle else {
            agentStatus.stringValue = "Install in /Applications first"
            agentStatus.textColor = .systemOrange
            daemonStatus.stringValue = "Install in /Applications first"
            daemonStatus.textColor = .systemOrange
            approvalBtn.isHidden = true
            errorArea.stringValue = "Install the built app with `make install`, then reopen /Applications/HagibisMapping.app. Service registration is disabled until the app runs from /Applications."
            errorArea.frame.size = NSSize(width: errorArea.frame.width, height: 40)
            errorArea.isHidden = false
            return
        }
        let a = SMAppService.agent(plistName: Self.agentPlist).status
        let d = SMAppService.daemon(plistName: Self.daemonPlist).status
        agentStatus.stringValue = Self.describe(a)
        agentStatus.textColor = a == .enabled ? .systemGreen : .secondaryLabelColor
        daemonStatus.stringValue = Self.describe(d)
        daemonStatus.textColor = d == .enabled ? .systemGreen : .secondaryLabelColor
        approvalBtn.isHidden = !(a == .requiresApproval || d == .requiresApproval)
    }

    private func register(_ service: SMAppService, what: String) {
        guard Self.isInstalledBundle else {
            refreshServices()
            return
        }
        errorArea.isHidden = true
        do { try service.register() }
        catch {
            errorArea.stringValue = "\(what) registration failed: \(error.localizedDescription)\n\(Self.devHints)"
            errorArea.frame.size = NSSize(width: errorArea.frame.width, height: 110)
            errorArea.isHidden = false
        }
        refreshServices()
    }

    @objc private func registerAgent() { register(.agent(plistName: Self.agentPlist), what: "Agent") }
    @objc private func registerDaemon() { register(.daemon(plistName: Self.daemonPlist), what: "Daemon") }
    @objc private func openLoginItems() { SMAppService.openSystemSettingsLoginItems() }

    private static var isInstalledBundle: Bool {
        Bundle.main.bundleURL.standardizedFileURL.path == "/Applications/HagibisMapping.app"
    }

    // MARK: TCC

    func updateTCC(_ granted: [String: Bool]) {
        let dot = { (_ k: String) -> (String, NSColor) in
            switch granted[k] {
            case .some(true):  return ("● Granted", .systemGreen)
            case .some(false): return ("○ Not granted", .systemRed)
            case .none:        return ("— unknown", .secondaryLabelColor)
            }
        }
        let (acc, accC) = dot("accessibility");   accStatus.stringValue = acc;   accStatus.textColor = accC
        let (inp, inpC) = dot("input_monitoring"); inputStatus.stringValue = inp; inputStatus.textColor = inpC
    }

    private func openPrivacy(_ anchor: String) {
        if let u = URL(string: "x-apple.systempreferences:com.apple.preference.security?\(anchor)") {
            NSWorkspace.shared.open(u)
        }
    }

    private func triggerPrompt(_ which: String) {
        delegate?.client.call(.tccTriggerPrompt(which: which)) { result in
            if case .failure(let e) = result { NSLog("[gui] TccTriggerPrompt(\(which)) failed: \(e.message)") }
            self.delegate?.refreshTcc()
        }
    }

    @objc private func promptAccessibility()        { triggerPrompt("accessibility") }
    @objc private func promptInputMonitoring()      { triggerPrompt("input_monitoring") }
    @objc private func openAccessibilitySettings()  { openPrivacy("Privacy_Accessibility") }
    @objc private func openInputMonitoringSettings() { openPrivacy("Privacy_ListenEvent") }
}
