import AppKit
import SwiftUI

// The tabbed Settings window opened by "Show Viga…". A SwiftUI TabView hosted
// in a plain NSWindow (the status-bar item stays AppKit). While the window is
// open the app switches to a .regular activation policy so it behaves like a
// real app (Dock icon + reliable focus + a working Edit menu for the text
// fields); it drops back to .accessory (menu-bar-only) when the window closes.

final class SettingsWindowController: NSWindowController, NSWindowDelegate {
    let model: SettingsModel
    private let onClose: () -> Void

    init(controller: AppController, onClose: @escaping () -> Void) {
        self.model = SettingsModel(controller: controller)
        self.onClose = onClose
        let window = NSWindow(
            contentRect: NSRect(x: 0, y: 0, width: 600, height: 580),
            styleMask: [.titled, .closable, .miniaturizable],
            backing: .buffered, defer: false)
        window.title = "Viga Settings"
        window.contentViewController = NSHostingController(rootView: SettingsView(model: model))
        window.isReleasedWhenClosed = false
        window.center()
        super.init(window: window)
        window.delegate = self
    }

    @available(*, unavailable)
    required init?(coder: NSCoder) { fatalError("not supported") }

    func show() {
        NSApp.setActivationPolicy(.regular)
        NSApp.activate(ignoringOtherApps: true)
        window?.makeKeyAndOrderFront(nil)
    }

    func windowShouldClose(_ sender: NSWindow) -> Bool {
        guard model.isDirty else { return true }
        let a = NSAlert()
        a.messageText = "Discard unsaved changes?"
        a.informativeText = "Some settings haven't been applied yet. Close and discard them?"
        a.addButton(withTitle: "Discard")
        a.addButton(withTitle: "Cancel")
        return a.runModal() == .alertFirstButtonReturn
    }

    func windowWillClose(_ notification: Notification) {
        NSApp.setActivationPolicy(.accessory)
        onClose()
    }
}

// MARK: - Controller wiring

extension AppController {
    /// Open (or bring forward) the Settings window.
    @objc func showSettings() {
        if settingsWindowController == nil {
            settingsWindowController = SettingsWindowController(controller: self) { [weak self] in
                self?.settingsWindowController = nil
            }
        }
        settingsWindowController?.show()
    }

    /// Open the Settings window (if needed) and navigate it to a section — the
    /// action behind the main-menu "Section" items.
    @objc func selectSection(_ sender: NSMenuItem) {
        guard let raw = sender.representedObject as? String,
              let s = SettingsSection(rawValue: raw) else { return }
        showSettings()
        settingsWindowController?.model.section = s
    }

    /// A minimal main menu so the standard editing shortcuts (Cmd+C/V/X/Z/A) work
    /// in the window's text fields and Cmd+W/Cmd+Q behave. Set once at launch; it
    /// only shows while the app is .regular (the Settings window open).
    func installMainMenu() {
        let main = NSMenu()

        let appItem = NSMenuItem()
        main.addItem(appItem)
        let appMenu = NSMenu()
        appMenu.addItem(withTitle: "About Viga", action: #selector(showAbout), keyEquivalent: "")
        appMenu.addItem(.separator())
        appMenu.addItem(withTitle: "Hide Viga", action: #selector(NSApplication.hide(_:)), keyEquivalent: "h")
        appMenu.addItem(.separator())
        appMenu.addItem(withTitle: "Quit Viga Controller", action: #selector(NSApplication.terminate(_:)), keyEquivalent: "q")
        appItem.submenu = appMenu

        let editItem = NSMenuItem()
        main.addItem(editItem)
        let editMenu = NSMenu(title: "Edit")
        editMenu.addItem(withTitle: "Undo", action: Selector(("undo:")), keyEquivalent: "z")
        editMenu.addItem(withTitle: "Redo", action: Selector(("redo:")), keyEquivalent: "Z")
        editMenu.addItem(.separator())
        editMenu.addItem(withTitle: "Cut", action: #selector(NSText.cut(_:)), keyEquivalent: "x")
        editMenu.addItem(withTitle: "Copy", action: #selector(NSText.copy(_:)), keyEquivalent: "c")
        editMenu.addItem(withTitle: "Paste", action: #selector(NSText.paste(_:)), keyEquivalent: "v")
        editMenu.addItem(withTitle: "Select All", action: #selector(NSText.selectAll(_:)), keyEquivalent: "a")
        editItem.submenu = editMenu

        // Section menu — the same categories as the sidebar, navigable from the
        // menu bar (⌘1…⌘8). Each item drives SettingsModel.section.
        let sectionItem = NSMenuItem()
        main.addItem(sectionItem)
        let sectionMenu = NSMenu(title: "Section")
        for (i, s) in SettingsSection.allCases.enumerated() {
            let mi = NSMenuItem(
                title: s.title, action: #selector(selectSection(_:)),
                keyEquivalent: i < 9 ? String(i + 1) : "")
            mi.target = self
            mi.representedObject = s.rawValue
            sectionMenu.addItem(mi)
        }
        sectionItem.submenu = sectionMenu

        let windowItem = NSMenuItem()
        main.addItem(windowItem)
        let windowMenu = NSMenu(title: "Window")
        windowMenu.addItem(withTitle: "Close", action: #selector(NSWindow.performClose(_:)), keyEquivalent: "w")
        windowMenu.addItem(withTitle: "Minimize", action: #selector(NSWindow.performMiniaturize(_:)), keyEquivalent: "m")
        windowItem.submenu = windowMenu

        NSApp.mainMenu = main
    }
}

// MARK: - Sections

/// The settings categories — shown all-at-once in the sidebar AND as a "Section"
/// menu in the main menu bar (each drives `SettingsModel.section`).
enum SettingsSection: String, CaseIterable, Identifiable {
    case status, connection, video, audio, display, input, redirection, multiuser, advanced, permissions
    var id: String { rawValue }
    var title: String {
        switch self {
        case .status: return "Status"
        case .connection: return "Connection"
        case .video: return "Video"
        case .audio: return "Audio"
        case .display: return "Display"
        case .input: return "Input"
        case .redirection: return "Redirection"
        case .multiuser: return "Multi-user"
        case .advanced: return "Advanced"
        case .permissions: return "Permissions"
        }
    }
    var icon: String {
        switch self {
        case .status: return "gauge.medium"
        case .connection: return "network"
        case .video: return "video"
        case .audio: return "speaker.wave.2"
        case .display: return "display"
        case .input: return "keyboard"
        case .redirection: return "arrow.left.arrow.right"
        case .multiuser: return "person.2"
        case .advanced: return "gearshape.2"
        case .permissions: return "lock.shield"
        }
    }
}

// MARK: - Root view

struct SettingsView: View {
    @ObservedObject var model: SettingsModel

    var body: some View {
        VStack(spacing: 0) {
            HStack(spacing: 0) {
                // All categories visible at once (System-Settings-style sidebar).
                List(SettingsSection.allCases, selection: Binding(
                    get: { model.section },
                    set: { if let s = $0 { model.section = s } })) { section in
                    Label(section.title, systemImage: section.icon).tag(section)
                }
                .listStyle(.sidebar)
                .frame(width: 176)

                Divider()

                detail.frame(maxWidth: .infinity, maxHeight: .infinity)
            }

            Divider()

            HStack {
                status
                Spacer()
                Button("Revert") { model.revert() }
                    .help("Discards unapplied draft changes and reloads saved settings from config.env.")
                    .disabled(!model.isDirty)
                Button("Apply") { model.apply() }
                    .keyboardShortcut("s", modifiers: .command)
                    .help("Saves changed settings to config.env and restarts the server with them.")
                    .disabled(!model.isDirty)
            }
            .padding(12)
        }
        .frame(width: 660, height: 560)
    }

    @ViewBuilder private var detail: some View {
        switch model.section {
        case .status: StatusView(model: model)
        case .connection: ConnectionTab(model: model)
        case .video: VideoTab(model: model)
        case .audio: AudioTab(model: model)
        case .display: DisplayTab(model: model)
        case .input: InputTab(model: model)
        case .redirection: RedirectionTab(model: model)
        case .multiuser: MultiUserTab(model: model)
        case .advanced: AdvancedTab(model: model)
        case .permissions: PermissionsTab(model: model)
        }
    }

    @ViewBuilder private var status: some View {
        if model.isDirty {
            Label("Unsaved changes — Apply to restart the server with them",
                  systemImage: "pencil.circle")
                .font(.callout).foregroundColor(.secondary)
        } else if model.lastAppliedAt != nil {
            Label(model.serverRunning ? "Applied — server restarted" : "Applied (server not running)",
                  systemImage: "checkmark.circle.fill")
                .font(.callout).foregroundColor(.secondary)
        } else {
            Text(model.serverRunning ? "Server running" : "Server stopped")
                .font(.callout).foregroundColor(.secondary)
        }
    }
}

// MARK: - Tabs

private struct ConnectionTab: View {
    @ObservedObject var model: SettingsModel
    var body: some View {
        Form {
            Section("Network") {
                Toggle("Allow connections from the network", isOn: Binding(
                    get: { model.allowNetwork },
                    set: { on in
                        if on {
                            let a = NSAlert()
                            a.messageText = "Allow connections from the network?"
                            a.informativeText = "Viga will listen on all interfaces (0.0.0.0), so other "
                                + "devices on your network can connect. Access still requires TLS and your "
                                + "macOS account password — enable only on a network you trust."
                            a.addButton(withTitle: "Allow")
                            a.addButton(withTitle: "Cancel")
                            NSApp.activate(ignoringOtherApps: true)
                            guard a.runModal() == .alertFirstButtonReturn else { return }
                        }
                        model.setAllowNetwork(on)
                    }))
                .help("Listens on all network interfaces (0.0.0.0) so other devices on your local network can connect over RDP. Enable to allow remote access from other machines; default is off (loopback 127.0.0.1:3390 only).")
                Text("Listens on all network interfaces (0.0.0.0) so other devices on your network can connect over RDP. Enable when accessing this Mac remotely; default is off (127.0.0.1, loopback only).")
                    .font(.caption).foregroundStyle(.secondary)
                HStack {
                    Text("Listening on")
                    Spacer()
                    Text(model.bindDisplay).foregroundColor(.secondary)
                }
            }
            Section("Account") {
                Button(model.controller.hasKeychainPassword()
                    ? "Change Account Password…" : "Set Account Password…") {
                    model.controller.setPassword()
                }
                .help("Stores your macOS account password in your login Keychain so the background server can authenticate incoming RDP clients. Required before clients can connect; default is unset.")
                Text("Stores your macOS account password in your login Keychain to authenticate RDP clients against your account. Set this before connecting; default is unset.")
                    .font(.caption).foregroundStyle(.secondary)
            }
            Section("Quick setup") {
                Button("Set Up Remote Desktop preset") { model.applyRemoteDesktopPreset() }
                    .help("Stages recommended remote desktop settings: virtual display, physical panel detach, H.264 video, and the app-switcher HUD. Review tabs before applying; default is manual configuration.")
                Text("Stages a headless virtual display, physical panel detach, H.264 video, and the app-switcher HUD into draft settings. Review tabs, then click Apply; default is manual setup.")
                    .font(.caption).foregroundStyle(.secondary)
            }
        }
        .formStyle(.grouped)
    }
}

private struct MultiUserTab: View {
    @ObservedObject var model: SettingsModel
    @State private var multiUser = false
    @State private var primaryUser = ""
    @State private var allowedUsers = ""
    @State private var loaded = false
    @State private var status = ""
    var body: some View {
        Form {
            Section("Multiple users") {
                Toggle("Enable multi-user", isOn: $multiUser)
                    .help("Allows concurrent remote sessions for separate macOS user accounts instead of turning them away. Additional sessions run without audio at native resolution; default is off.")
                Text("Allows multiple users to connect simultaneously in separate sessions. Additional non-console users run at native resolution without audio due to macOS limits; default is off.")
                    .font(.caption).foregroundStyle(.secondary)
            }
            Section("Primary user") {
                TextField("account short name (optional)", text: $primaryUser)
                    .textFieldStyle(.roundedBorder)
                    .help("Designates which macOS account receives a dedicated virtual display, HiDPI, dynamic resolution, and audio under multi-user mode. Default is blank (no designated primary).")
                Text("Designates a primary user who receives a dedicated virtual display, HiDPI, dynamic resolution, and audio. Leave blank if all sessions should be treated equally; default is blank.")
                    .font(.caption).foregroundStyle(.secondary)
            }
            Section("Allow-list (optional)") {
                TextField("comma-separated short names", text: $allowedUsers)
                    .textFieldStyle(.roundedBorder)
                    .help("Restricts RDP access strictly to the specified comma-separated macOS account short names. Leave blank to allow any account that passes authentication; default is blank (all allowed).")
                Text("Restricts RDP login access to specific comma-separated macOS short account names. Set this to whitelist accounts; default is blank (any authenticated account can connect).")
                    .font(.caption).foregroundStyle(.secondary)
            }
            Section {
                Button("Save Policy… (requires admin)") {
                    let ok = model.controller.writePolicy(
                        primaryUser: primaryUser.trimmingCharacters(in: .whitespaces),
                        multiUser: multiUser,
                        allowedUsers: allowedUsers.trimmingCharacters(in: .whitespaces))
                    status = ok
                        ? "Saved — the broker applies it on the next connection."
                        : "Not saved (cancelled or the multi-user stack isn't installed)."
                }
                .help("Writes multi-user policy to /Library/Application Support/Viga/policy.env using administrator privileges. Applied by the broker on the next connection without restarting.")
                if !status.isEmpty {
                    Text(status).font(.caption).foregroundStyle(.secondary)
                }
                Text("Saves multi-user settings to /Library/Application Support/Viga/policy.env with admin privileges, applied by the broker on next connection. Requires packaging/install-multiuser.sh; default is unconfigured.")
                    .font(.caption).foregroundStyle(.secondary)
            }
        }
        .formStyle(.grouped)
        .onAppear {
            guard !loaded else { return }
            let p = model.controller.readPolicy()
            multiUser = (p["MULTI_USER"] ?? "0") == "1"
            primaryUser = p["PRIMARY_USER"] ?? ""
            allowedUsers = p["ALLOWED_USERS"] ?? ""
            loaded = true
        }
    }
}

private struct VideoTab: View {
    @ObservedObject var model: SettingsModel
    var body: some View {
        Form {
            Section {
                Toggle("H.264 video (EGFX / AVC420)", isOn: model.boolBinding("ENABLE_H264"))
                    .help("Streams the screen encoded with hardware H.264 over EGFX instead of uncompressed bitmaps, drastically reducing bandwidth. Recommended for all modern clients; default is off.")
                Text("Streams screen updates as hardware-accelerated H.264 video over EGFX for high frame rates with far less bandwidth. Recommended for all modern clients; default is off (legacy bitmaps).")
                    .font(.caption).foregroundStyle(.secondary)
            }
            Section("Bitrate") {
                Stepper(value: Binding(
                    get: { Int(model.bitrateMbps) ?? 6 },
                    set: { model.setBitrate(String($0)) }), in: 1...50) {
                    Text("Ceiling: \(model.bitrateMbps) Mbps")
                }
                .disabled(!model.bool("ENABLE_H264"))
                .help("Sets the maximum H.264 video encoding bitrate ceiling in megabits per second. Increase on fast local networks for sharper video or decrease on slow connections; default is 6 Mbps.")
                Text("Sets the maximum H.264 video bitrate ceiling. Increase on fast local networks for sharper picture quality or lower on slow connections; default is 6 Mbps.")
                    .font(.caption).foregroundStyle(.secondary)

                Toggle("Adaptive bitrate (lower under congestion)", isOn: model.boolBinding("ADAPTIVE_BITRATE"))
                    .disabled(!model.bool("ENABLE_H264"))
                    .help("Dynamically scales video bitrate below the ceiling during network queueing or packet loss and climbs back when clear. Enable on Wi-Fi or remote links to avoid freezes; default is off.")
                Text("Dynamically lowers video bitrate under network congestion and restores it when the link clears. Enable on Wi-Fi or WAN connections to prevent stutter and freezes; default is off.")
                    .font(.caption).foregroundStyle(.secondary)
            }
            Section {
                Toggle("HiDPI capture (Retina pixels)", isOn: model.boolBinding("HIDPI"))
                    .help("Captures the physical display at full 2x Retina backing resolution (~4× pixels) for crisp text. Enable on high-DPI client displays; disables live client resize; default is off.")
                Text("Captures the primary display at native 2x Retina resolution for razor-sharp text. Best on fast links with H.264; mstsc can feel laggy and live client resize is disabled; default is off.")
                    .font(.caption).foregroundStyle(.secondary)
            }
        }
        .formStyle(.grouped)
    }
}

private struct AudioTab: View {
    @ObservedObject var model: SettingsModel
    var body: some View {
        Form {
            Section {
                Toggle("AAC audio", isOn: model.boolBinding("ENABLE_AAC"))
                    .help("Compresses forwarded system audio using AAC-LC (~128 kbps vs ~1.4 Mbps PCM). Enable on remote or metered connections; adds ~40–50 ms latency so default is off (uncompressed PCM).")
                Text("Compresses forwarded audio as AAC-LC (~11× less bandwidth than PCM). Enable over slow or remote connections; adds ~40–50 ms encoder latency, so default is off (uncompressed PCM).")
                    .font(.caption).foregroundStyle(.secondary)
            }
        }
        .formStyle(.grouped)
    }
}

private struct DisplayTab: View {
    @ObservedObject var model: SettingsModel
    var body: some View {
        Form {
            Section("Virtual display") {
                Toggle("Headless virtual display", isOn: model.boolBinding("VIRTUAL_DISPLAY"))
                    .help("Attaches an independent virtual display for remote clients instead of mirroring the local screen. Enable for headless use or remote privacy; default is off.")
                Text("Attaches an independent virtual monitor for the remote session instead of mirroring the physical screen, leaving the Mac display free. Enable for headless use; default is off.")
                    .font(.caption).foregroundStyle(.secondary)

                Picker("Resolution", selection: Binding(
                    get: { model.resolution }, set: { model.setResolution($0) })) {
                    ForEach(AppController.resolutions, id: \.2) { w, h, label in
                        Text(label).tag("\(w)x\(h)")
                    }
                }
                .disabled(!model.bool("VIRTUAL_DISPLAY"))
                .help("Sets the starting resolution of the headless virtual display. Change to match your remote client monitor's resolution; default is 1920 × 1080 (1080p).")
                Text("Sets the initial resolution of the virtual display. Change to match your client display's resolution and aspect ratio; default is 1920 × 1080 (1080p).")
                    .font(.caption).foregroundStyle(.secondary)
            }
            Section("Primary screen (while connected)") {
                Picker("Physical panel", selection: Binding(
                    get: { model.primaryMode }, set: { model.setPrimaryMode($0) })) {
                    Text("Keep local screen on").tag("none")
                    Text("Detach — move apps to remote").tag("detach")
                    Text("Blank — keep apps on Mac (lockable)").tag("shield")
                    Text("Blank — keep apps on Mac (can't lock)").tag("capture")
                }
                .pickerStyle(.radioGroup)
                .help("Controls physical monitors while connected. Detach disables panels and moves windows to remote; Shield covers with a lockable black window; Capture gamma-blacks displays. Experimental/Advanced: Detach/Capture carry OS display risks and Capture blocks locking; default is Keep local screen on.")
                Text("Experimental/Advanced: Controls the physical Mac screen while connected. Detach disables panels and moves apps to remote; Shield blanks with a lockable black window; Capture gamma-blacks but prevents locking. Default is Keep local screen on.")
                    .font(.caption).foregroundStyle(.secondary)
            }
            Section("Lock while away (experimental)") {
                let headless = model.primaryMode != "none"
                Toggle("Lock the Mac when the last client disconnects",
                       isOn: model.boolBinding("LOCK_ON_DISCONNECT"))
                    .disabled(!headless)
                    .help("Experimental: Launches the screen saver ~25 s after the last client disconnects, locking the Mac if password requirement is set to Immediately in macOS settings. Default is off.")
                Text("Experimental: Starts the screen saver ~25 s after the last client disconnects to lock the Mac (requires password set to Immediately in macOS Lock Screen settings). Default is off.")
                    .font(.caption).foregroundStyle(.secondary)

                Toggle("Unlock it automatically when a client reconnects",
                       isOn: model.boolBinding("AUTO_UNLOCK"))
                    .disabled(!headless)
                    .help("Experimental/Advanced (Risky): Automatically types your stored account password into the macOS lock screen on RDP reconnect. Anyone physically present at the Mac gains full desktop access while unlocked; default is off.")
                Text("Experimental/Advanced (Risky): Automatically types your account password into the lock screen on reconnect so you can access a locked Mac remotely. Anyone physically at the Mac has full desktop access while unlocked; default is off.")
                    .font(.caption).foregroundStyle(.secondary)

                if !headless {
                    Text("Needs one of the Detach/Blank modes above.")
                        .font(.caption).foregroundStyle(.secondary)
                } else if model.bool("LOCK_ON_DISCONNECT") && !model.bool("AUTO_UNLOCK") {
                    Text("Without automatic unlock you'll need to be at the Mac to unlock it — "
                        + "a remote-only Mac would be unreachable once it locks.")
                        .font(.caption).foregroundColor(.orange)
                }
            }
        }
        .formStyle(.grouped)
    }
}

private struct InputTab: View {
    @ObservedObject var model: SettingsModel
    var body: some View {
        Form {
            Section("Keyboard") {
                Picker("Layout", selection: model.stringBinding("KEYBOARD_LAYOUT", default: "")) {
                    ForEach(AppController.keyboardLayouts, id: \.0) { spec, label in
                        Text(label).tag(spec)
                    }
                }
                .help("Translates client typing keys to Unicode characters using this layout without changing the Mac's own input source. Select to force a layout if auto-detection fails; default is Auto-detected (US/no translation).")
                Text("Translates client typing keys to Unicode characters using this layout without changing the Mac's own input source. Select to force a layout if auto-detection fails; default is Auto-detected.")
                    .font(.caption).foregroundStyle(.secondary)
            }
            Section("Windows shortcuts") {
                Toggle("Remap Ctrl → Cmd (copy/paste etc.)", isOn: model.boolBinding("MAP_CTRL_TO_CMD"))
                    .help("Remaps standard Windows shortcuts (Ctrl+C, Ctrl+V, Ctrl+Z, etc.) to Mac Command equivalents for Windows muscle memory. Standalone terminals are auto-excluded; default is off.")
                Text("Remaps Windows editing shortcuts like Ctrl+C and Ctrl+V to Command equivalents for Windows muscle memory. Standalone terminals are automatically excluded; default is off.")
                    .font(.caption).foregroundStyle(.secondary)
                if model.bool("MAP_CTRL_TO_CMD") {
                    ExcludeAppsView(model: model)
                }
            }
            Section("App switching") {
                Toggle("Option+Tab switches apps", isOn: model.boolBinding("ALT_TAB_SWITCH"))
                    .help("Treats Option+Tab (sent as Alt+Tab by PC clients) as Cmd+Tab to cycle macOS applications. Enable if your client traps the Windows key; default is off.")
                Text("Allows Option+Tab (sent by PC clients as Alt+Tab) to cycle running apps like Cmd+Tab. Enable if your client intercepts Windows+Tab; default is off.")
                    .font(.caption).foregroundStyle(.secondary)

                Toggle("App-switcher HUD overlay", isOn: model.boolBinding("APP_SWITCHER_HUD"))
                    .help("Displays an on-screen application icon overlay on the remote screen when cycling apps with Cmd+Tab or Option+Tab. Enable for visual feedback; default is off.")
                Text("Draws an on-screen application icon row during Cmd+Tab and Option+Tab switching so you can see which app is selected. Enable for visual feedback; default is off.")
                    .font(.caption).foregroundStyle(.secondary)

                Toggle("Un-minimize on Cmd+Tab", isOn: model.boolBinding("UNMINIMIZE"))
                    .help("Automatically restores and un-minimizes windows from the Dock when cycling to an app via Cmd+Tab. Enable for Windows-style window restoration; default is off (native macOS behavior).")
                Text("Automatically restores minimized windows from the Dock when switching to an app via Cmd+Tab. Enable if you want minimized windows restored on switch; default is off (native macOS behavior).")
                    .font(.caption).foregroundStyle(.secondary)
            }
        }
        .formStyle(.grouped)
    }
}

private struct ExcludeAppsView: View {
    @ObservedObject var model: SettingsModel
    var body: some View {
        let custom = model.excludeList().filter { bundle in
            !AppController.remapExcludeApps.contains { $0.0 == bundle }
        }
        Text("Keep Ctrl unmapped in these apps so embedded terminals and native shortcuts stay intact. Standalone terminals are automatically excluded; default is unexcluded.")
            .font(.caption).foregroundStyle(.secondary)
        ForEach(AppController.remapExcludeApps, id: \.0) { bundle, label in
            Toggle(label, isOn: Binding(
                get: { model.isExcluded(bundle) },
                set: { model.toggleExclude(bundle, $0) }))
            .help("Keeps Ctrl unmapped in \(label) so embedded terminals and native Ctrl shortcuts remain untouched. Default is unexcluded.")
            Text("Keeps Ctrl unmapped in \(label) (e.g. so Ctrl+C stays SIGINT in integrated terminals); default is unexcluded.")
                .font(.caption).foregroundStyle(.secondary)
        }
        ForEach(custom, id: \.self) { bundle in
            Toggle(bundle, isOn: Binding(
                get: { model.isExcluded(bundle) },
                set: { model.toggleExclude(bundle, $0) }))
            .help("Keeps Ctrl unmapped in \(bundle) so native Ctrl shortcuts remain untouched. Default is unexcluded.")
            Text("Keeps Ctrl unmapped in \(bundle); default is unexcluded.")
                .font(.caption).foregroundStyle(.secondary)
        }
        HStack {
            Button("Add app…") { model.addExcludeApp() }
                .help("Select an application bundle from /Applications to add to the Ctrl→Cmd exclusion list.")
            if !model.excludeList().isEmpty {
                Button("Clear list") { model.setExcludeList([]) }
                    .help("Removes all applications from the custom Ctrl→Cmd exclusion list.")
            }
        }
    }
}

private struct RedirectionTab: View {
    @ObservedObject var model: SettingsModel
    var body: some View {
        Form {
            Text("The connecting client must also opt in to each redirection.")
                .font(.caption).foregroundStyle(.secondary)
            Section("Drive") {
                Toggle("Drive redirection", isOn: model.boolBinding("ENABLE_DRIVE_REDIRECTION"))
                    .help("Mounts redirected client drives as real read-write NFS volumes in Finder. Enable to transfer and edit client files from your Mac; client must also opt in; default is off.")
                Text("Mounts redirected client folders and drives as read-write volumes in Finder using an in-process NFS server. Enable to browse client files (client must opt in); default is off.")
                    .font(.caption).foregroundStyle(.secondary)
            }
            Section("Smart card") {
                Toggle("Smart-card redirection", isOn: model.boolBinding("ENABLE_SMARTCARD_REDIRECTION"))
                    .help("Forwards the client's smart card reader over MS-RDPESC to macOS PC/SC applications. Requires the one-time IFD handler installation and an attached USB trigger device; default is off.")
                Text("Forwards client smart-card readers to macOS PC/SC apps for authentication. Requires one-time IFD handler install and an attached USB trigger device (client must opt in); default is off.")
                    .font(.caption).foregroundStyle(.secondary)
                Button("Install smart-card handler…") { model.controller.installSmartcardHandler() }
                    .help("Installs the macrdp PC/SC driver bundle into /usr/local/libexec/SmartCardServices/drivers with administrator privileges.")
                Text("Installs the IFD driver into system directories and binds it to your chosen USB trigger device. Required once before using smart cards; default is not installed.")
                    .font(.caption).foregroundStyle(.secondary)
            }
            Section("Camera") {
                Toggle("Camera redirection", isOn: model.boolBinding("ENABLE_CAMERA_REDIRECTION"))
                    .help("Streams the client webcam over MS-RDPECAM and presents it as a native “macrdp Camera” in Zoom, Photo Booth, and FaceTime. Requires one-time system extension activation; default is off.")
                Text("Forwards the client webcam over MS-RDPECAM to appear as “macrdp Camera” in Photo Booth, Zoom, and FaceTime. Requires one-time system extension install (client must opt in); default is off.")
                    .font(.caption).foregroundStyle(.secondary)
                Button("Enable macrdp Camera…") { model.controller.enableCameraRedirection() }
                    .help("Installs and activates the CoreMediaIO camera system extension in macOS System Settings so apps can use the redirected webcam.")
                Text("Installs and activates the CoreMediaIO system extension needed to register “macrdp Camera” with macOS. Must be approved once in System Settings; default is not installed.")
                    .font(.caption).foregroundStyle(.secondary)
            }
        }
        .formStyle(.grouped)
    }
}

private struct AdvancedTab: View {
    @ObservedObject var model: SettingsModel
    var body: some View {
        Form {
            Section("UDP multitransport (experimental)") {
                Toggle("Offer UDP multitransport", isOn: model.boolBinding("ENABLE_UDP_MULTITRANSPORT"))
                    .help("Experimental/Advanced: Binds an auxiliary reliable UDP transport (MS-RDPEMT) on the same port alongside TCP. Enable for lower latency on clean networks; default is off.")
                Text("Experimental/Advanced: Offers an auxiliary reliable UDP listener on the same port for supported RDP clients. Best for low-latency LAN connections; default is off.")
                    .font(.caption).foregroundStyle(.secondary)

                Toggle("Move video onto UDP (clean link only)", isOn: model.boolBinding("UDP_MIGRATE_EGFX"))
                    .disabled(!model.bool("ENABLE_UDP_MULTITRANSPORT"))
                    .help("Experimental/Advanced: Migrates the H.264 video stream onto the reliable UDP tunnel via Soft-Sync. Use only on clean, low-latency local networks; packet loss can freeze video; default is off.")
                Text("Experimental/Advanced: Moves H.264 video onto the reliable UDP tunnel via Soft-Sync. Use only on clean, low-latency LANs; packet loss can freeze video until reconnect; default is off.")
                    .font(.caption).foregroundStyle(.secondary)
            }
            Section("Diagnostics") {
                Toggle("Live statistics endpoint", isOn: model.boolBinding("STATS_ENDPOINT"))
                    .help("Exposes an in-memory loopback telemetry endpoint (127.0.0.1:40245) used by the Status tab to display live bitrate, link RTT, queue delay, and FPS. Default is off.")
                Text("Enables a read-only loopback telemetry endpoint (127.0.0.1:40245) so the Status tab can display live H.264 bitrate, round-trip time, and FPS. Takes effect on Apply; default is off.")
                    .font(.caption).foregroundStyle(.secondary)
            }
            Section("Extra flags") {
                TextField("Extra flags", text: model.stringBinding("EXTRA_FLAGS"), prompt: Text("e.g. --bitrate 6"))
                    .help("Advanced: Passes custom command-line arguments directly to the server binary (e.g. --fps 60 or --cursor-scale 1.5). Default is empty.")
                Text("Advanced: Passes additional command-line flags verbatim to the server binary for options not exposed in the GUI. Default is empty.")
                    .font(.caption).foregroundStyle(.secondary)
            }
            Section {
                Button("Edit config.env directly…") { model.controller.editConfig() }
                    .help("Opens ~/Library/Application Support/Viga/config.env in your default text editor to inspect or modify all settings directly.")
                Text("Opens config.env in your default editor for direct access to all configuration variables. Changes take effect on next server restart; default is managed by GUI.")
                    .font(.caption).foregroundStyle(.secondary)

                Button("Open Logs") { model.controller.openLogs() }
                    .help("Opens the server log (~/Library/Logs/viga.log) to inspect real-time connection events, diagnostic traces, and errors.")
                Text("Opens the server log (~/Library/Logs/viga.log) in Console or your text editor to diagnose connection issues, authentication events, and errors.")
                    .font(.caption).foregroundStyle(.secondary)
            }
        }
        .formStyle(.grouped)
    }
}

private struct PermissionsTab: View {
    @ObservedObject var model: SettingsModel
    @State private var screen: Bool = Permissions.isScreenRecordingGranted
    @State private var accessibility: Bool = Permissions.isAccessibilityGranted
    @State private var automation: Bool = Permissions.isAutomationGranted

    var body: some View {
        Form {
            Text("Viga requires Screen Recording, Accessibility, and System Events Automation permissions. Grants apply to both the controller and the server.")
                .font(.caption).foregroundStyle(.secondary)
            Section("Screen Recording") {
                permRow(granted: screen) { Permissions.openScreenRecordingSettings() }
                Text("Required for the server to capture and stream the display to remote clients. Grant this permission to Viga.app in System Settings.")
                    .font(.caption).foregroundStyle(.secondary)
            }
            Section("Accessibility") {
                permRow(granted: accessibility) { Permissions.openAccessibilitySettings() }
                Text("Required to inject keyboard and mouse events and manage window focus during remote sessions. Grant this to Viga.app in System Settings.")
                    .font(.caption).foregroundStyle(.secondary)
            }
            Section("System Events Automation") {
                permRow(granted: automation) { Permissions.openAutomationSettings() }
                Text("Required to forward macOS shortcuts (Spotlight, app switching) and handle remote paste.")
                    .font(.caption).foregroundStyle(.secondary)
            }
            Section {
                HStack(spacing: 12) {
                    Button("Request all") {
                        Permissions.requestAll()
                        for delay in [1.0, 3.0, 5.0] {
                            DispatchQueue.main.asyncAfter(deadline: .now() + delay) { refresh() }
                        }
                    }
                    .help("Triggers Screen Recording, Accessibility, and System Events Automation prompts in sequence.")

                    Button("Open System Settings") {
                        Permissions.openSystemSettingsForMissing()
                        for delay in [2.0, 5.0] {
                            DispatchQueue.main.asyncAfter(deadline: .now() + delay) { refresh() }
                        }
                    }
                    .help("Opens System Settings for any missing permissions.")

                    Spacer()

                    Button("Refresh status") { refresh() }
                        .help("Re-checks permission status.")
                }
            }
        }
        .formStyle(.grouped)
        .onAppear(perform: refresh)
        .onReceive(Timer.publish(every: 2.0, on: .main, in: .common).autoconnect()) { _ in
            refresh()
        }
    }

    private func refresh() {
        screen = Permissions.isScreenRecordingGranted
        accessibility = Permissions.isAccessibilityGranted
        automation = Permissions.isAutomationGranted
    }

    @ViewBuilder private func permRow(granted: Bool, open: @escaping () -> Void) -> some View {
        HStack {
            if granted {
                Label("Granted", systemImage: "checkmark.circle.fill").foregroundColor(.green)
            } else {
                Label("Not granted", systemImage: "xmark.circle.fill").foregroundColor(.red)
            }
            Spacer()
            Button("Open System Settings…", action: open)
                .help("Opens macOS System Settings to Privacy & Security to grant permission.")
        }
    }
}

// MARK: - Status (live, read-only)

/// Process-level stats sampled from `ps` (no server change needed).
struct ServerStats {
    let running: Bool
    let pid: Int
    let uptime: String
    let rssMB: Double
    let cpu: Double
    let memPct: Double
    static let stopped = ServerStats(running: false, pid: 0, uptime: "", rssMB: 0, cpu: 0, memPct: 0)
}

/// The currently-connected RDP client, from `lsof` (established TCP on the RDP
/// port) + the server log's fingerprint line.
struct ConnectionInfo {
    let connected: Bool
    let ip: String?
    let name: String?
    let build: String?
    static let none = ConnectionInfo(connected: false, ip: nil, name: nil, build: nil)
}

/// Live H.264 telemetry from the server's opt-in loopback stats endpoint.
struct LiveStats {
    let bitrateBps: Int
    let ceilingBps: Int
    let rttMs: Int
    let queueMs: Int
    let fps: Int
    let frames: Int
    let adaptive: Bool
}

private struct StatusView: View {
    @ObservedObject var model: SettingsModel
    @State private var stats: ServerStats = .stopped
    @State private var conn: ConnectionInfo = .none
    @State private var live: LiveStats?
    // Only ticks while this pane is on screen (subscription cancels on disappear).
    private let tick = Timer.publish(every: 2, on: .main, in: .common).autoconnect()

    var body: some View {
        Form {
            Section("Server") {
                row("Status", stats.running ? "Running (pid \(stats.pid))" : "Stopped")
                if stats.running {
                    row("Uptime", stats.uptime.isEmpty ? "—" : stats.uptime)
                    row("Memory", String(format: "%.0f MB  (%.1f%% of RAM)", stats.rssMB, stats.memPct))
                    row("CPU", String(format: "%.1f%%", stats.cpu))
                }
            }
            Section("Connection") {
                if conn.connected {
                    row("Client", conn.name ?? "connected")
                    if let ip = conn.ip { row("Address", ip) }
                    if let b = conn.build { row("Windows build", b) }
                } else {
                    Text(stats.running ? "No client connected." : "Server not running.")
                        .foregroundColor(.secondary)
                }
            }
            if conn.connected {
                Section("Video (H.264)") {
                    if let l = live {
                        row("Bitrate", bitrateText(l))
                        row("Frame rate", "\(l.fps) fps")
                        if l.rttMs > 0 { row("Link RTT", "\(l.rttMs) ms") }
                        if l.adaptive { row("Standing queue", "\(l.queueMs) ms") }
                        row("Frames sent", "\(l.frames)")
                    } else {
                        Text("Turn on “Live statistics endpoint” in Advanced (then Apply) to see "
                            + "bitrate, link RTT and frame-rate here. Shown only over H.264.")
                            .font(.caption).foregroundColor(.secondary)
                    }
                }
            }
        }
        .formStyle(.grouped)
        .onAppear(perform: refresh)
        .onReceive(tick) { _ in refresh() }
    }

    private func refresh() {
        // Gather off the main thread — serverStats/currentConnection/liveStats each
        // shell out (launchctl/ps/lsof/nc); doing that on the main thread every 2 s
        // would jank the UI. Publish the results back on main.
        let controller = model.controller
        DispatchQueue.global(qos: .utility).async {
            let s = controller.serverStats()
            let c = controller.currentConnection()
            let l = c.connected ? controller.liveStats() : nil
            DispatchQueue.main.async {
                stats = s
                conn = c
                live = l
            }
        }
    }

    private func bitrateText(_ l: LiveStats) -> String {
        let mbps = Double(l.bitrateBps) / 1_000_000
        if l.adaptive, l.ceilingBps > 0 {
            return String(format: "%.1f Mbps  (ceiling %.0f)", mbps, Double(l.ceilingBps) / 1_000_000)
        }
        return String(format: "%.1f Mbps", mbps)
    }

    private func row(_ key: String, _ value: String) -> some View {
        HStack {
            Text(key)
            Spacer()
            Text(value).foregroundColor(.secondary).textSelection(.enabled)
        }
    }
}

// MARK: - Stats gathering + About (controller-side, no server change)

/// Pull `client_name=…` / `client_build=…` style values out of a log line.
private func logCapture(_ line: String, _ pattern: String) -> String? {
    guard let r = line.range(of: pattern, options: .regularExpression) else { return nil }
    let m = String(line[r])
    if let eq = m.firstIndex(of: "=") { return String(m[m.index(after: eq)...]) }
    return m
}

extension AppController {
    /// Live RSS / CPU / uptime of the server process (via `ps`).
    func serverStats() -> ServerStats {
        guard let pid = agentState().pid else { return .stopped }
        let out = run("/bin/ps", ["-o", "rss=,%cpu=,etime=,%mem=", "-p", String(pid)])
        let f = out.stdout.split(whereSeparator: { $0 == " " || $0 == "\n" || $0 == "\t" }).map(String.init)
        guard f.count >= 4 else {
            return ServerStats(running: true, pid: pid, uptime: "—", rssMB: 0, cpu: 0, memPct: 0)
        }
        return ServerStats(
            running: true, pid: pid, uptime: f[2],
            rssMB: (Double(f[0]) ?? 0) / 1024, cpu: Double(f[1]) ?? 0, memPct: Double(f[3]) ?? 0)
    }

    /// The connected RDP client, if any (established TCP on the RDP port via
    /// `lsof`, with client name/build best-effort from the server log).
    func currentConnection() -> ConnectionInfo {
        guard let pid = agentState().pid else { return .none }
        let port = (readConfig()["BIND"] ?? "127.0.0.1:3390").split(separator: ":").last.map(String.init) ?? "3390"
        let out = run("/usr/sbin/lsof", ["-nP", "-p", String(pid), "-iTCP", "-sTCP:ESTABLISHED"])
        var ip: String?
        for raw in out.stdout.split(separator: "\n") {
            let line = String(raw)
            guard let arrow = line.range(of: "->") else { continue }
            // The RDP client connection is the one whose LOCAL endpoint is the RDP
            // port (loopback helper channels have other local ports).
            guard line[..<arrow.lowerBound].hasSuffix(":\(port)") else { continue }
            let host = line[arrow.upperBound...].split(separator: ":").first.map(String.init)
            if let h = host, h != "127.0.0.1", h != "::1", !h.isEmpty { ip = h; break }
        }
        guard let clientIP = ip else { return .none }
        var name: String?
        var build: String?
        for line in logTail() where line.contains("client fingerprint client_name=") {
            name = logCapture(line, #"client_name=(\S+)"#)   // later lines win
            build = logCapture(line, #"client_build=(\d+)"#)
        }
        return ConnectionInfo(connected: true, ip: clientIP, name: name, build: build)
    }

    /// Live H.264 telemetry from the server's opt-in loopback stats endpoint
    /// (nil if it isn't enabled / not reachable). `nc` reads the single JSON line
    /// the endpoint writes on connect, then exits when the server closes; `</dev/null`
    /// so it never waits on stdin and `-w 1` caps it if the port isn't listening.
    func liveStats() -> LiveStats? {
        // The port is interpolated into a shell command below, and config.env is
        // user-editable — so validate it's a real port number (digits, 1…65535).
        // A non-numeric value can never reach the shell; it falls back to 40245.
        let raw = readConfig()["STATS_PORT"].flatMap { $0.isEmpty ? nil : $0 } ?? "40245"
        let port = UInt16(raw).flatMap { $0 == 0 ? nil : String($0) } ?? "40245"
        let out = run("/bin/bash", ["-c", "/usr/bin/nc -w 1 127.0.0.1 \(port) </dev/null 2>/dev/null"])
        guard let data = out.stdout.data(using: .utf8),
              let o = try? JSONSerialization.jsonObject(with: data) as? [String: Any] else { return nil }
        func int(_ k: String) -> Int { (o[k] as? NSNumber)?.intValue ?? 0 }
        func bool(_ k: String) -> Bool { (o[k] as? NSNumber)?.boolValue ?? false }
        return LiveStats(
            bitrateBps: int("bitrate_bps"), ceilingBps: int("ceiling_bps"),
            rttMs: int("rtt_ms"), queueMs: int("queue_delay_ms"),
            fps: int("fps"), frames: int("frames_sent"), adaptive: bool("adaptive"))
    }

    /// The standard macOS About panel, populated with the app version + a short
    /// description + the live server status.
    @objc func showAbout() {
        NSApp.setActivationPolicy(.regular)
        NSApp.activate(ignoringOtherApps: true)
        let version = Bundle.main.infoDictionary?["CFBundleShortVersionString"] as? String ?? "?"
        let st = agentState()
        let statusLine: String
        if let pid = st.pid { statusLine = "Server: running (pid \(pid))" }
        else if st.loaded { statusLine = "Server: installed, stopped" }
        else { statusLine = "Server: not installed" }
        let body = "Native RDP server for macOS.\n\n"
            + "RDP clients connect over TLS to your Mac and get the desktop with keyboard, "
            + "mouse, clipboard and audio — plus optional H.264 video, headless virtual "
            + "displays, and drive / smart-card / camera / USB redirection.\n\n"
            + statusLine
        let opts: [NSApplication.AboutPanelOptionKey: Any] = [
            .applicationName: "Viga",
            .applicationVersion: version,
            .credits: NSAttributedString(
                string: body,
                attributes: [.font: NSFont.systemFont(ofSize: 11), .foregroundColor: NSColor.labelColor]),
        ]
        NSApp.orderFrontStandardAboutPanel(options: opts)
    }
}
