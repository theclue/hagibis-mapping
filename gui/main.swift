import AppKit
import Foundation
import ServiceManagement

// The GUI is a pure client of the per-user hagibis-agent over the NDJSON
// Unix-socket protocol (see docs/protocol.md): no in-process engine, no
// elevation, no IOKit. AgentClient.swift owns the socket; Onboarding.swift
// owns service registration / TCC setup.

// ── Key capture text field ──────────────────────────────────────────────

class KeyCaptureField: NSTextField {
    override func performKeyEquivalent(with event: NSEvent) -> Bool {
        interpret(event); return true
    }
    override func keyDown(with event: NSEvent) { interpret(event) }
    override func flagsChanged(with event: NSEvent) {}

    private func interpret(_ event: NSEvent) {
        var parts: [String] = []
        let flags = event.modifierFlags.intersection(.deviceIndependentFlagsMask)
        if flags.contains(.control) { parts.append("Ctrl") }
        if flags.contains(.shift) { parts.append("Shift") }
        if flags.contains(.option) { parts.append("Alt") }
        if flags.contains(.command) { parts.append("Cmd") }
        let key = event.charactersIgnoringModifiers?.uppercased() ?? ""
        let mapped: String? = switch event.keyCode {
            case 36: "Enter"; case 48: "Tab"; case 49: "Space"; case 51: "Backspace"
            case 53: "Escape"; case 117: "Delete"
            case 115: "Home"; case 119: "End"; case 116: "PageUp"; case 121: "PageDown"
            case 122: "F1"; case 120: "F2"; case 99: "F3"; case 118: "F4"
            case 96: "F5"; case 97: "F6"; case 98: "F7"; case 100: "F8"
            case 101: "F9"; case 109: "F10"; case 103: "F11"; case 111: "F12"
            case 105: "F13"; case 107: "F14"; case 113: "F15"
            case 126: "ArrowUp"; case 125: "ArrowDown"
            case 123: "ArrowLeft"; case 124: "ArrowRight"
            default: nil
        }
        if let m = mapped, !m.isEmpty { parts.append(m) }
        else if key.count == 1 { parts.append(key) }
        else { return }
        let combo = parts.joined(separator: "+")
        stringValue = combo
    }
}

// ── App Delegate ────────────────────────────────────────────────────────

class AppDelegate: NSObject, NSApplicationDelegate, NSWindowDelegate {
    var statusItem: NSStatusItem!
    var fallbackTimer: Timer?
    var window: NSWindow?
    var editor: NSWindow?

    // Agent client + last-known state (the engine lives in the agent now).
    let client = AgentClient()
    var connected = false
    var engineState = "stopped"          // stopped | starting | running | error
    var configCache: [String: Any] = [:] // from ConfigGet
    var tccGranted: [String: Bool] = [:] // from TccStatus
    var agentItem: NSMenuItem!, tccAccItem: NSMenuItem!, tccInputItem: NSMenuItem!
    var onboarding: OnboardingController?
    var didAutoStart = false

    var statusField: NSTextField!, appField: NSTextField!
    var btnTL: NSTextField!, btnTLh: NSTextField!, btnBR: NSTextField!, btnBRh: NSTextField!
    var knobCW: NSTextField!, knobCCW: NSTextField!, knobClick: NSTextField!
    var playField: NSTextField!

    // Editor controls (single-event only)
    var edAppDropdown: NSPopUpButton!
    var edKey: String = ""
    var edConfig: [String: Any] = [:]
    var edRadioKey: NSButton!, edRadioMedia: NSButton!, edRadioMouse: NSButton!
    var edKeyField: KeyCaptureField!
    var edMediaDropdown: NSPopUpButton!
    var edMouseDropdown: NSPopUpButton!
    var edLabelField: NSTextField!
    var edCurType: String = "Keyboard"

    // Defaults shown when stopped
    let devTL = "Cmd+R", devTLh = "Ctrl+Q", devBR = "Cmd+F13", devBRh = "Ctrl+3"
    let devCW = "Vol+", devCCW = "Vol−", devClick = "Mute", devPlay = "Play/Pause"
    let dispW: CGFloat = 300
    var focusedAppId: String = ""

// ── App lifecycle ──────────────────────────────────────────────────────

    func applicationDidFinishLaunching(_ n: Notification) {
        statusItem = NSStatusBar.system.statusItem(withLength: NSStatusItem.variableLength)
        if let b = statusItem.button { b.title = "?HM"; b.font = .monospacedDigitSystemFont(ofSize: 12, weight: .bold) }
        let m = NSMenu()
        let toggleMenuItem = NSMenuItem(title: "Start", action: #selector(toggleEngine), keyEquivalent: "")
        m.addItem(toggleMenuItem)
        agentItem = NSMenuItem(title: "Agent: offline", action: nil, keyEquivalent: "")
        agentItem.isEnabled = false
        m.addItem(agentItem)
        tccAccItem = NSMenuItem(title: "Accessibility: —", action: nil, keyEquivalent: "")
        tccAccItem.isEnabled = false
        m.addItem(tccAccItem)
        tccInputItem = NSMenuItem(title: "Input Monitoring: —", action: nil, keyEquivalent: "")
        tccInputItem.isEnabled = false
        m.addItem(tccInputItem)
        m.addItem(.separator())
        m.addItem(NSMenuItem(title: "Show Monitor", action: #selector(showWindow), keyEquivalent: ""))
        m.addItem(NSMenuItem(title: "Setup & Permissions…", action: #selector(showSetup), keyEquivalent: ""))
        m.addItem(.separator())
        m.addItem(NSMenuItem(title: "About Hagibis Mapping", action: #selector(showAbout), keyEquivalent: ""))
        m.addItem(NSMenuItem(title: "Quit", action: #selector(quitApp), keyEquivalent: "q"))
        statusItem.menu = m

        client.onStateChange = { [weak self] st in self?.applyConnState(st) }
        client.onReady = { [weak self] in self?.onAgentReady() }
        client.onEvent = { [weak self] ev, payload in self?.handleAgentEvent(ev, payload) }
        client.start()

        // Engine state arrives via EngineStateChanged pushes; this slow tick
        // is only a fallback poll + focused-app refresh for the monitor pills.
        fallbackTimer = Timer.scheduledTimer(withTimeInterval: 5, repeats: true) { [weak self] _ in
            self?.fallbackTick()
        }

        // First-run: if the agent/daemon services are not enabled, walk the
        // user through registration + TCC instead of silently showing "?HM".
        let a = SMAppService.agent(plistName: OnboardingController.agentPlist).status
        let d = SMAppService.daemon(plistName: OnboardingController.daemonPlist).status
        if a != .enabled || d != .enabled { showSetup() }
    }

    @objc func showSetup() {
        if onboarding == nil { onboarding = OnboardingController(appDelegate: self) }
        onboarding?.show()
    }

// ── Engine control (RPC: EngineStart / EngineStop) ─────────────────────

    @objc func startEngine() {
        client.call(.engineStart) { [weak self] res in
            switch res {
            case .success(let v):
                if let r = JSONValue.decode(v, as: EngineStatusResult.self) { self?.applyEngineState(r.state) }
            case .failure(let e):
                NSLog("[gui] EngineStart failed: \(e.message)")
            }
        }
    }
    @objc func stopEngine() {
        client.call(.engineStop) { [weak self] res in
            if case .success(let v) = res,
               let r = JSONValue.decode(v, as: EngineStatusResult.self) { self?.applyEngineState(r.state) }
        }
    }
    @objc func toggleEngine() {
        if engineState == "running" || engineState == "starting" { stopEngine() } else { startEngine() }
    }

// ── Agent connection + status ───────────────────────────────────────────

    func applyConnState(_ st: AgentClient.State) {
        connected = (st == .ready)
        agentItem?.title = "Agent: " + (st == .ready ? "connected" : st == .connecting ? "connecting…" : "offline")
        if !connected { engineState = "stopped" }
        refreshStatusVisuals()
    }

    func onAgentReady() {
        // Initial snapshots; afterwards state flows through push events.
        client.call(.engineStatus) { [weak self] res in
            if case .success(let v) = res,
               let r = JSONValue.decode(v, as: EngineStatusResult.self) { self?.applyEngineState(r.state) }
        }
        refreshConfig()
        refreshTcc()
        // follow=true arms LogLine notifications for the LogLine event.
        client.call(.logTail(follow: true)) { _ in }
        if !didAutoStart {            // preserve the old launch auto-start
            didAutoStart = true
            startEngine()
        }
    }

    func handleAgentEvent(_ ev: AgentEvent, _ payload: JSONValue?) {
        switch ev {
        case .engineStateChanged:
            if let p = decodePayload(payload, EngineStatePayload.self) { applyEngineState(p.state) }
        case .deviceAttached:
            if let p = decodePayload(payload, DeviceIdPayload.self) { NSLog("[agent] device attached: \(p.device_id)") }
        case .deviceSeized:
            if let p = decodePayload(payload, DeviceIdPayload.self) { NSLog("[agent] device seized: \(p.device_id)") }
        case .deviceRejected:
            if let p = decodePayload(payload, DeviceRejectedPayload.self) { NSLog("[agent] device rejected: \(p.device_id) (\(p.reason ?? "?"))") }
        case .tccDenied:
            if let p = decodePayload(payload, TccDeniedPayload.self) { NSLog("[agent] WARNING: action blocked, missing TCC permission: \(p.which)") }
            refreshTcc()
        case .configReloaded:
            refreshConfig()
        case .trustPinRequest:
            if let p = decodePayload(payload, TrustPinRequestPayload.self) { promptTrust(deviceId: p.device_id, name: p.name) }
        case .logLine:
            if let p = decodePayload(payload, LogLinePayload.self) { NSLog("[agent][\(p.level)] \(p.line)") }
        }
    }

    func decodePayload<T: Decodable>(_ payload: JSONValue?, _ type: T.Type) -> T? {
        guard let payload else { return nil }
        return JSONValue.decode(payload, as: type)
    }

    func applyEngineState(_ state: String) {
        engineState = state
        refreshStatusVisuals()
    }

    func refreshStatusVisuals() {
        let running = connected && engineState == "running"
        let dot = { (s: String) -> String in
            if !self.connected { return "… Agent offline" }
            switch s {
            case "running":  return "● Running"
            case "starting": return "◐ Starting"
            case "error":    return "✕ Error"
            default:         return "○ Stopped"
            }
        }
        let title: String
        if !connected { title = "?HM" }
        else if running { title = "●HM" }
        else if engineState == "error" { title = "!HM" }
        else { title = "○HM" }
        statusItem?.button?.title = title
        if let tmi = statusItem?.menu?.item(at: 0) {
            tmi.title = (engineState == "running" || engineState == "starting") ? "Stop" : "Start"
        }
        statusField?.stringValue = dot(engineState)
        applyLabels()
    }

    // The live per-key LEDs of the old in-process status JSON have no agent
    // equivalent (the protocol exposes engine/devices state only), so pills
    // show the effective mapping for the current focus, resolved client-side
    // from ConfigGet (focused-app profile > defaults > shipped defaults).
    func applyLabels() {
        guard window != nil else { return }
        let pills: [(NSTextField?, String, String)] = [
            (btnTL, "button_top_left", devTL),
            (btnTLh, "button_top_left_hold", devTLh),
            (btnBR, "button_bottom_right", devBR),
            (btnBRh, "button_bottom_right_hold", devBRh),
            (knobCW, "knob_cw", devCW),
            (knobCCW, "knob_ccw", devCCW),
            (knobClick, "knob_click", devClick),
            (playField, "play_pause", devPlay),
        ]
        for (f, tag, dev) in pills {
            f?.stringValue = "○ \(effectiveLabel(tag, dev))"
            f?.textColor = NSColor(white: 0.15, alpha: 1)
        }
    }

    func effectiveMapping(_ tag: String) -> [String: Any]? {
        if !focusedAppId.isEmpty,
           let profiles = configCache["profiles"] as? [[String: Any]],
           let prof = profiles.first(where: { ($0["app_id"] as? String) == focusedAppId }),
           let m = prof["mappings"] as? [String: Any],
           let e = m[tag] as? [String: Any] {
            return e
        }
        return (configCache["default"] as? [String: Any])?[tag] as? [String: Any]
    }

    func effectiveLabel(_ tag: String, _ fallback: String) -> String {
        guard let evt = effectiveMapping(tag) else { return fallback }
        if let l = evt["label"] as? String, !l.isEmpty { return l }
        switch evt["type"] as? String {
        case "Keyboard":
            if let b = evt["binding"] as? String, !b.isEmpty { return b }
        case "MediaKey":
            if let kt = exactUInt8Value(evt["key_type"]),
               let mk = mediaKeys.first(where: { $0.keyType == kt }) {
                return mk.label
            }
        case "MouseClick":
            if let btn = exactUInt8Value(evt["button"]),
               let mg = mouseGestures.first(where: { $0.type == "MouseClick" && $0.btn == btn }) {
                return mg.label
            }
        case "MouseScroll":
            if let dy = exactDoubleValue(evt["dy"]),
               let mg = mouseGestures.first(where: { $0.type == "MouseScroll" && ($0.dy > 0) == (dy > 0) }) {
                return mg.label
            }
        default: break
        }
        return fallback
    }

    func fallbackTick() {
        if connected {
            client.call(.engineStatus) { [weak self] res in
                if case .success(let v) = res,
                   let r = JSONValue.decode(v, as: EngineStatusResult.self) { self?.applyEngineState(r.state) }
            }
        }
        refreshFocusedApp()
    }

    // Focused app is tracked locally (NSWorkspace) — the agent protocol does
    // not carry a focus field. Keep the previous value while our own windows
    // are frontmost so the per-app profile highlight doesn't flicker away.
    func refreshFocusedApp() {
        let app = NSWorkspace.shared.frontmostApplication
        if app?.bundleIdentifier != Bundle.main.bundleIdentifier {
            focusedAppId = app?.bundleIdentifier ?? ""
            appField?.stringValue = app?.localizedName ?? "—"
        }
        refreshStatusVisuals()
    }

    func refreshTcc() {
        client.call(.tccStatus) { [weak self] res in
            guard let self, case .success(let v) = res,
                  let r = JSONValue.decode(v, as: TccStatusResult.self) else { return }
            self.tccGranted = Dictionary(uniqueKeysWithValues: r.entries.map { ($0.name, $0.granted) })
            let name = { (k: String) in self.tccGranted[k] == true ? "●" : "○" }
            self.tccAccItem?.title = "Accessibility: \(name("accessibility"))"
            self.tccInputItem?.title = "Input Monitoring: \(name("input_monitoring"))"
            self.onboarding?.updateTCC(self.tccGranted)
        }
    }

    func promptTrust(deviceId: String, name: String) {
        let alert = NSAlert()
        alert.messageText = "Device pending trust"
        alert.informativeText = "\(name) (\(deviceId)) requested exclusive access.\n\nThis interface cannot approve or block devices. The device remains Pending and no trust action occurred. Use the development CLI to discover it:\n./target/debug/hagibis_hub_mapper discover --config-index N\n\nTo make a trust decision, include it in the same combined invocation/session (do not run discovery and the decision as separate sessions):\n./target/debug/hagibis_hub_mapper discover --config-index N --pin --identity-index M\nor\n./target/debug/hagibis_hub_mapper discover --config-index N --block --identity-index M\n\nReplace N with the config index and M with the observed identity index. See README.md, “Explicit discovery and trust,” for the workflow."
        alert.alertStyle = .informational
        alert.addButton(withTitle: "OK")
        _ = alert.runModal()
    }

// ── Monitor window ───────────────────────────────────────────────────

    @objc func showWindow() {
        if window == nil { createWindow() }
        NSApp.setActivationPolicy(.regular)
        window?.makeKeyAndOrderFront(nil)
        NSApp.activate(ignoringOtherApps: true)
        refreshFocusedApp()
    }

    func makePill(_ xf: Double, _ yf: Double, _ ra: Bool, _ w: CGFloat, _ tag: String,
                  _ iv: NSImageView, _ imgDH: CGFloat, _ s: CGFloat) -> NSTextField {
        let pw: CGFloat = 65 * s
        let ox: CGFloat = ra ? CGFloat(1 - 0.10) * w - pw : CGFloat(xf) * w
        let oy = imgDH - CGFloat(yf) * imgDH - 14
        let bg = NSView(frame: NSRect(x: ox - 4, y: oy - 1, width: pw + 8, height: 18))
        bg.wantsLayer = true; bg.layer?.backgroundColor = NSColor(white: 1, alpha: 0.8).cgColor
        bg.layer?.cornerRadius = 4
        bg.toolTip = tag
        iv.addSubview(bg)
        let f = NSTextField(labelWithString: "○ —")
        f.font = .monospacedDigitSystemFont(ofSize: 10, weight: .regular)
        f.textColor = NSColor(white: 0.15, alpha: 1)
        f.frame = NSRect(x: ox, y: oy, width: pw, height: 16)
        f.isEnabled = false
        iv.addSubview(f)
        return f
    }

    func createWindow() {
        let imgH: CGFloat = 230, imgW: CGFloat = 229
        let s = dispW / imgW, imgDH = imgH * s
        let winW = dispW + 40, winH = imgDH + 80
        let w = NSWindow(contentRect: NSRect(x: 0, y: 0, width: winW, height: winH),
                         styleMask: [.titled, .closable, .miniaturizable],
                         backing: .buffered, defer: false)
        w.title = "Hagibis Mapping"; w.center(); w.isReleasedWhenClosed = false; w.delegate = self
        guard let cv = w.contentView else { return }
        let iv = NSImageView(frame: NSRect(x: 20, y: 60, width: dispW, height: imgDH))
        iv.imageScaling = .scaleProportionallyUpOrDown
        if let rp = Bundle.main.resourcePath { iv.image = NSImage(contentsOfFile: rp + "/hub.png") }
        if iv.image == nil {
            let execDir = URL(fileURLWithPath: CommandLine.arguments[0]).deletingLastPathComponent().path
            iv.image = NSImage(contentsOfFile: execDir + "/hub.png")
        }
        if iv.image == nil { iv.wantsLayer = true; iv.layer?.backgroundColor = NSColor.darkGray.cgColor }
        cv.addSubview(iv)

        let pad = 0.10
        btnTL   = makePill(pad, 0.12, false, dispW, "button_top_left", iv, imgDH, s)
        btnTLh  = makePill(pad, 0.22, false, dispW, "button_top_left_hold", iv, imgDH, s)
        btnBR   = makePill(1 - pad, 0.78, true, dispW, "button_bottom_right", iv, imgDH, s)
        btnBRh  = makePill(1 - pad, 0.88, true, dispW, "button_bottom_right_hold", iv, imgDH, s)
        knobCCW = makePill(0.22, 0.48, false, dispW, "knob_ccw", iv, imgDH, s)
        knobCW  = makePill(0.54, 0.48, false, dispW, "knob_cw", iv, imgDH, s)
        knobClick = makePill(0.38, 0.58, false, dispW, "knob_click", iv, imgDH, s)
        playField = makePill(1 - pad, 0.12, true, dispW, "play_pause", iv, imgDH, s)

        // Single gesture recognizer on the parent image view — hit-test
        // the background subview that was clicked. This avoids the
        // NSTextField-interception problem entirely.
        let rec = NSClickGestureRecognizer(target: self, action: #selector(pillClicked))
        iv.addGestureRecognizer(rec)

        statusField = NSTextField(labelWithString: "● Running")
        statusField.font = .systemFont(ofSize: 12, weight: .semibold)
        statusField.frame = NSRect(x: 20, y: 42, width: winW - 40, height: 16); cv.addSubview(statusField)
        appField = NSTextField(labelWithString: "—")
        appField.font = .systemFont(ofSize: 11); appField.textColor = .secondaryLabelColor
        appField.frame = NSRect(x: 220, y: 42, width: 200, height: 16); cv.addSubview(appField)
        let btn = NSButton(title: "Stop", target: self, action: #selector(toggleEngine))
        btn.bezelStyle = .rounded; btn.controlSize = .regular
        btn.frame = NSRect(x: 20, y: 10, width: 80, height: 28); cv.addSubview(btn)
        window = w
    }

    @objc func pillClicked(_ sender: NSClickGestureRecognizer) {
        guard let iv = sender.view as? NSImageView else { return }
        let pt = sender.location(in: iv)
        // Iterate subviews in reverse (front-to-back) to find the hit bg
        for sv in iv.subviews.reversed() where sv.toolTip != nil && !(sv.toolTip?.isEmpty ?? true) {
            if sv.frame.contains(pt) {
                edKey = sv.toolTip!
                openEditor()
                return
            }
        }
    }

// ── About / Quit ─────────────────────────────────────────────────────

    @objc func showAbout() {
        NSApp.setActivationPolicy(.regular)
        NSApp.orderFrontStandardAboutPanel(nil)
        NSApp.activate(ignoringOtherApps: true)
    }
    @objc func quitApp() {
        fallbackTimer?.invalidate(); fallbackTimer = nil
        // Quitting the GUI leaves the engine running in the agent on purpose.
        client.stop()
        NSApp.terminate(nil)
    }
    func windowShouldClose(_ s: NSWindow) -> Bool { s.orderOut(nil); NSApp.setActivationPolicy(.accessory); return false }
}

// ── Config helpers ─────────────────────────────────────────────────────

extension AppDelegate {

    func myLog(_ level: Int32, _ cat: String, _ msg: String) {
        // Local console only — the shared engine log lives in the agent
        // (surfaced here via LogTail/LogLine pushes, see handleAgentEvent).
        // `level` mirrors the Rust LogLevel ordinals (Error=0 … Debug=3).
        let tag: String = switch level {
        case 0: "ERROR"
        case 1: "WARN"
        case 2: "INFO"
        case 3: "DEBUG"
        default: "L\(level)"
        }
        NSLog("[gui][\(tag)][\(cat)] \(msg)")
    }

    // ConfigGet is async over the socket; the UI reads the cache, which is
    // refreshed on connect, after saves, and on every ConfigReloaded push.
    func readConfig() -> [String: Any]? {
        configCache.isEmpty ? nil : configCache
    }

    func refreshConfig() {
        client.call(.configGet) { [weak self] res in
            guard let self, case .success(let v) = res else { return }
            self.configCache = v.asConfig
            self.applyLabels()
        }
    }

    func saveConfig(_ dict: [String: Any], completion: @escaping (Bool, String?) -> Void) {
        client.call(.configSave(json: JSONValue(any: dict))) { [weak self] res in
            guard let self else { return }
            switch res {
            case .success:
                self.configCache = dict
                // Mirror the old save+reload pair; the ConfigReloaded push
                // refreshes the authoritative cache from disk right after.
                self.client.call(.configReload) { _ in }
                completion(true, nil)
            case .failure(let e):
                completion(false, e.message)
            }
        }
    }

    func openApps() -> [(String, String)] {
        NSWorkspace.shared.runningApplications
            .filter { $0.activationPolicy == .regular && $0.bundleIdentifier != nil }
            .compactMap { app in
                guard let bid = app.bundleIdentifier, !bid.isEmpty else { return nil }
                return (bid, app.localizedName ?? bid)
            }
    }

    func appChoices() -> [(id: String, name: String)] {
        var seen: Set<String> = []
        var out: [(String, String)] = []
        for (bid, name) in openApps() { if seen.insert(bid).inserted { out.append((bid, name)) } }
        if let cfg = readConfig(),
           let profiles = cfg["profiles"] as? [[String: Any]] {
            for p in profiles {
                guard let bid = p["app_id"] as? String, !bid.isEmpty else { continue }
                if seen.insert(bid).inserted {
                    out.append((bid, p["app_name"] as? String ?? bid))
                }
            }
        }
        out.sort { $0.1.localizedCaseInsensitiveCompare($1.1) == .orderedAscending }
        return out
    }
}

// ── Binding Editor ─────────────────────────────────────────────────────

struct MediaKeyItem { let label: String; let keyType: UInt8 }
struct MouseItem { let label: String; let type: String; let btn: UInt8; let dx: Double; let dy: Double }

// Only media keys supported by BOTH platforms are offered. macOS
// inject_media_key accepts 0,1,7,16; Windows accepts 0,1,7,16,17,18.
// Brightness+/− and Eject are macOS-only system events and are excluded
// here so a binding saved on macOS does not silently fail on Windows.
let mediaKeys: [MediaKeyItem] = [
    MediaKeyItem(label: "Vol+", keyType: 0), MediaKeyItem(label: "Vol−", keyType: 1), MediaKeyItem(label: "Mute", keyType: 7),
    MediaKeyItem(label: "Play/Pause", keyType: 16),
]

let mouseGestures: [MouseItem] = [
    MouseItem(label: "Left Click", type: "MouseClick", btn: 1, dx: 0, dy: 0),
    MouseItem(label: "Right Click", type: "MouseClick", btn: 2, dx: 0, dy: 0),
    MouseItem(label: "Middle Click", type: "MouseClick", btn: 3, dx: 0, dy: 0),
    MouseItem(label: "Scroll Up", type: "MouseScroll", btn: 0, dx: 0, dy: 3),
    MouseItem(label: "Scroll Down", type: "MouseScroll", btn: 0, dx: 0, dy: -3),
]

extension AppDelegate {

    func openEditor() {
        guard !edKey.isEmpty else { return }
        // Fetch a fresh ConfigGet before showing the editor (old behaviour:
        // the editor always started from the live config on disk).
        client.call(.configGet) { [weak self] res in
            guard let self else { return }
            switch res {
            case .success(let v):
                self.configCache = v.asConfig
                self.buildEditor()
            case .failure(let e):
                let alert = NSAlert()
                alert.messageText = "Agent unavailable"
                alert.informativeText = e.message
                alert.alertStyle = .warning
                alert.runModal()
            }
        }
    }

    func buildEditor() {
        edConfig = readConfig() ?? [:]
        guard !edConfig.isEmpty, !edKey.isEmpty else { return }
        refreshFocusedApp()

        let winW: CGFloat = 420, winH: CGFloat = 360
        let win = NSWindow(contentRect: NSRect(x: 0, y: 0, width: winW, height: winH),
                           styleMask: [.titled, .closable],
                           backing: .buffered, defer: false)
        win.title = "Edit Binding"
        win.center(); win.isReleasedWhenClosed = false
        guard let cv = win.contentView else { return }

        // App dropdown
        let appLbl = NSTextField(labelWithString: "Application:")
        appLbl.frame = NSRect(x: 20, y: winH - 44, width: 80, height: 16)
        cv.addSubview(appLbl)
        edAppDropdown = NSPopUpButton(frame: NSRect(x: 105, y: winH - 50, width: 230, height: 24))
        edAppDropdown.addItem(withTitle: "Default")
        for (bid, name) in appChoices() {
            edAppDropdown.addItem(withTitle: name)
            edAppDropdown.lastItem?.representedObject = bid
        }
        cv.addSubview(edAppDropdown)
        edAppDropdown.target = self; edAppDropdown.action = #selector(edAppChanged)
        let hint = NSTextField(labelWithString: "Open the app if not listed.")
        hint.font = .systemFont(ofSize: 10); hint.textColor = .secondaryLabelColor
        hint.frame = NSRect(x: 20, y: winH - 68, width: 380, height: 14)
        cv.addSubview(hint)

        // Control title
        let title = NSTextField(labelWithString: "Control: \(edKey.replacingOccurrences(of: "_", with: " ").capitalized)")
        title.font = .systemFont(ofSize: 11, weight: .medium)
        title.frame = NSRect(x: 20, y: winH - 95, width: 380, height: 16)
        cv.addSubview(title)

        // ── Radio buttons vertically stacked, fields to their right ─────
        let radioX: CGFloat = 20, fieldX: CGFloat = 170, rowH: CGFloat = 28
        let startY = winH - 130

        edRadioKey = NSButton(radioButtonWithTitle: "Keyboard Shortcut", target: self, action: #selector(edTypeChanged))
        edRadioKey.frame = NSRect(x: radioX, y: startY, width: 145, height: rowH); cv.addSubview(edRadioKey)

        edRadioMedia = NSButton(radioButtonWithTitle: "Media Key", target: self, action: #selector(edTypeChanged))
        edRadioMedia.frame = NSRect(x: radioX, y: startY - rowH, width: 145, height: rowH); cv.addSubview(edRadioMedia)

        edRadioMouse = NSButton(radioButtonWithTitle: "Mouse Gesture", target: self, action: #selector(edTypeChanged))
        edRadioMouse.frame = NSRect(x: radioX, y: startY - rowH * 2, width: 145, height: rowH); cv.addSubview(edRadioMouse)

        // Ensure mutual exclusion: all three call the same action.
        // iOS-style grouping via superview works on macOS when same action + same target.

        // Key combo field (aligned with "Keyboard Shortcut" row)
        edKeyField = KeyCaptureField(frame: NSRect(x: fieldX, y: startY + 3, width: 140, height: 22))
        edKeyField.isBordered = true; edKeyField.font = .monospacedDigitSystemFont(ofSize: 11, weight: .regular)
        edKeyField.backgroundColor = .controlBackgroundColor
        cv.addSubview(edKeyField)

        // Media key dropdown (aligned with "Media Key" row)
        edMediaDropdown = NSPopUpButton(frame: NSRect(x: fieldX, y: startY - rowH - 1, width: 140, height: 22))
        for mk in mediaKeys { edMediaDropdown.addItem(withTitle: mk.label) }
        edMediaDropdown.isEnabled = false
        cv.addSubview(edMediaDropdown)

        // Mouse gesture dropdown (aligned with "Mouse Gesture" row)
        edMouseDropdown = NSPopUpButton(frame: NSRect(x: fieldX, y: startY - rowH * 2 - 1, width: 140, height: 22))
        for mg in mouseGestures { edMouseDropdown.addItem(withTitle: mg.label) }
        edMouseDropdown.isEnabled = false
        cv.addSubview(edMouseDropdown)

        // Optional label
        edLabelField = NSTextField(frame: NSRect(x: fieldX + 150, y: startY + 3, width: 90, height: 22))
        edLabelField.isBordered = true; edLabelField.font = .systemFont(ofSize: 11)
        edLabelField.placeholderString = "Label"
        cv.addSubview(edLabelField)

        // Default: Keyboard selected
        edRadioKey.state = .on
        edCurType = "Keyboard"

        // Save / Cancel
        let cancelBtn = NSButton(title: "Cancel", target: self, action: #selector(closeEditor))
        cancelBtn.bezelStyle = .rounded; cancelBtn.controlSize = .regular
        cancelBtn.frame = NSRect(x: winW - 180, y: 12, width: 80, height: 28)
        cv.addSubview(cancelBtn)
        let saveBtn = NSButton(title: "Save", target: self, action: #selector(saveAndCloseEditor))
        saveBtn.bezelStyle = .rounded; saveBtn.controlSize = .regular
        saveBtn.frame = NSRect(x: winW - 95, y: 12, width: 80, height: 28)
        cv.addSubview(saveBtn)

        editor = win
        self.window?.addChildWindow(win, ordered: .above)
        win.makeKeyAndOrderFront(nil)

        populateEditor(initial: true)
        myLog(2, "editor", "opened for key=\(edKey)")
    }

    @objc func edTypeChanged(_ sender: NSButton) {
        edRadioKey.state = (sender === edRadioKey) ? .on : .off
        edRadioMedia.state = (sender === edRadioMedia) ? .on : .off
        edRadioMouse.state = (sender === edRadioMouse) ? .on : .off

        let isKey = sender === edRadioKey
        let isMedia = sender === edRadioMedia
        edCurType = isKey ? "Keyboard" : isMedia ? "MediaKey" : "MouseClick"

        // Ghost inactive rows (isEnabled=false), don't hide them
        edKeyField.isEnabled = isKey
        edMediaDropdown.isEnabled = isMedia
        edMouseDropdown.isEnabled = !isKey && !isMedia
    }

    @objc func edAppChanged() { populateEditor() }

    func populateEditor(initial: Bool = false) {
        guard let profiles = edConfig["profiles"] as? [[String: Any]],
              let defaults = edConfig["default"] as? [String: Any]
        else { return }

        // On initial load, set dropdown to the focused app (if it has a
        // profile) or Default. On user-driven change, keep the dropdown
        // where the user left it.
        if initial {
            var found = false
            if !focusedAppId.isEmpty {
                for i in 1..<edAppDropdown.numberOfItems {
                    if edAppDropdown.item(at: i)?.representedObject as? String == focusedAppId {
                        edAppDropdown.selectItem(at: i)
                        found = true
                        break
                    }
                }
            }
            if !found { edAppDropdown.selectItem(at: 0) }
        }

        // Read selected app from dropdown (after any initial-position fix)
        let selIdx = edAppDropdown.indexOfSelectedItem
        let selAppId: String? = selIdx > 0
            ? (edAppDropdown.selectedItem?.representedObject as? String)
            : nil

        // Look up mapping: profile for selected app, else defaults
        var evt: [String: Any]?
        if let bid = selAppId,
           let profile = profiles.first(where: { ($0["app_id"] as? String) == bid }),
           let m = profile["mappings"] as? [String: Any],
           let e = m[edKey] as? [String: Any] {
            evt = e
        } else {
            evt = defaults[edKey] as? [String: Any]
        }

        guard let evt, let type = evt["type"] as? String else {
            // No mapping exists for this key — clear fields
            edCurType = "Keyboard"
            edRadioKey.state = .on; edRadioMedia.state = .off; edRadioMouse.state = .off
            edKeyField.isEnabled = true; edKeyField.stringValue = ""
            edMediaDropdown.isEnabled = false
            edMouseDropdown.isEnabled = false
            edLabelField.stringValue = ""
            return
        }

        edCurType = type
        if type == "Keyboard" {
            edRadioKey.state = .on; edRadioMedia.state = .off; edRadioMouse.state = .off
            edKeyField.isEnabled = true
            edMediaDropdown.isEnabled = false
            edMouseDropdown.isEnabled = false
            edKeyField.stringValue = evt["binding"] as? String ?? ""
        } else if type == "MediaKey" {
            edRadioKey.state = .off; edRadioMedia.state = .on; edRadioMouse.state = .off
            edKeyField.isEnabled = false
            edMediaDropdown.isEnabled = true
            edMouseDropdown.isEnabled = false
            if let kt = exactUInt8Value(evt["key_type"]),
               let idx = mediaKeys.firstIndex(where: { $0.keyType == kt }) {
                edMediaDropdown.selectItem(at: idx)
            }
        } else if type == "MouseClick" || type == "MouseScroll" {
            edRadioKey.state = .off; edRadioMedia.state = .off; edRadioMouse.state = .on
            edKeyField.isEnabled = false
            edMediaDropdown.isEnabled = false
            edMouseDropdown.isEnabled = true
            if type == "MouseClick", let btn = exactUInt8Value(evt["button"]) {
                if let idx = mouseGestures.firstIndex(where: { $0.btn == btn }) {
                    edMouseDropdown.selectItem(at: idx)
                }
            } else if type == "MouseScroll", let dy = exactDoubleValue(evt["dy"]) {
                if dy > 0, let idx = mouseGestures.firstIndex(where: { $0.label == "Scroll Up" }) { edMouseDropdown.selectItem(at: idx) }
                else if dy < 0, let idx = mouseGestures.firstIndex(where: { $0.label == "Scroll Down" }) { edMouseDropdown.selectItem(at: idx) }
            }
        }
        edLabelField.stringValue = evt["label"] as? String ?? ""
    }

    @objc func closeEditor() {
        myLog(2, "editor", "closed without save")
        editor?.close(); editor = nil
    }

    @objc func saveAndCloseEditor() {
        guard let chosenAppName = edAppDropdown.selectedItem?.title else { closeEditor(); return }
        let chosenAppId: String? = edAppDropdown.selectedItem?.title == "Default" ? nil : (edAppDropdown.selectedItem?.representedObject as? String)

        var evt: [String: Any] = ["type": edCurType]
        if let l = edLabelField?.stringValue, !l.isEmpty { evt["label"] = l }

        switch edCurType {
        case "Keyboard":
            guard let b = edKeyField?.stringValue, !b.isEmpty else { closeEditor(); return }
            evt["binding"] = b
        case "MediaKey":
            let idx = edMediaDropdown.indexOfSelectedItem
            guard idx >= 0, idx < mediaKeys.count else { closeEditor(); return }
            evt["key_type"] = Int(mediaKeys[idx].keyType)
        default:
            let idx = edMouseDropdown.indexOfSelectedItem
            guard idx >= 0, idx < mouseGestures.count else { closeEditor(); return }
            let mg = mouseGestures[idx]
            evt["type"] = mg.type
            if mg.type == "MouseClick" { evt["button"] = Int(mg.btn) }
            else if mg.type == "MouseScroll" { evt["dx"] = 0.0; evt["dy"] = mg.dy }
        }

        // Apply to config dict
        if chosenAppId == nil {
            if var d = edConfig["default"] as? [String: Any] {
                d[edKey] = evt
                edConfig["default"] = d
            }
        } else {
            var profiles = edConfig["profiles"] as? [[String: Any]] ?? []
            if let idx = profiles.firstIndex(where: { ($0["app_id"] as? String) == chosenAppId }) {
                if var m = profiles[idx]["mappings"] as? [String: Any] {
                    m[edKey] = evt
                    profiles[idx]["mappings"] = m
                }
            } else {
                // We are in this branch only because chosenAppId != nil; still
                // avoid the force unwrap.
                guard let chosenAppId else { closeEditor(); return }
                let newProfile: [String: Any] = [
                    "app_id": chosenAppId,
                    "app_name": chosenAppName,
                    "mappings": [edKey: evt],
                ]
                profiles.append(newProfile)
            }
            edConfig["profiles"] = profiles
        }

        myLog(2, "editor", "saving key=\(edKey) app=\(chosenAppName) type=\(edCurType)")
        saveConfig(edConfig) { [weak self] ok, msg in
            guard let self else { return }
            if ok {
                self.closeEditor()
            } else {
                let alert = NSAlert()
                alert.messageText = "Save failed"
                alert.informativeText = "The configuration could not be written: \(msg ?? "unknown error")"
                alert.alertStyle = .warning
                alert.runModal()
            }
        }
    }
}

// ── App entry ───────────────────────────────────────────────────────────

let app = NSApplication.shared
let delegate = AppDelegate()
app.delegate = delegate
app.setActivationPolicy(.accessory)
app.run()
