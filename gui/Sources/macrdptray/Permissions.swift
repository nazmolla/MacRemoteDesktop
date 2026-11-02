import AppKit
import ApplicationServices
import CoreGraphics
import CoreServices
import SwiftUI

// Helper for managing and requesting macOS TCC permissions: Screen Recording,
// Accessibility, and System Events Automation. The controller and server are signed
// with the same bundle identifier (ca.nazmi.portico), so TCC grants apply to both.

enum Permissions {
    private(set) static var hasConfirmedAutomation: Bool = false

    // MARK: - Screen Recording

    static var isScreenRecordingGranted: Bool {
        CGPreflightScreenCaptureAccess()
    }

    @discardableResult
    static func requestScreenRecording() -> Bool {
        CGRequestScreenCaptureAccess()
    }

    // MARK: - Accessibility

    static var isAccessibilityGranted: Bool {
        AXIsProcessTrusted()
    }

    @discardableResult
    static func requestAccessibility() -> Bool {
        let options = ["AXTrustedCheckOptionPrompt": true] as CFDictionary
        return AXIsProcessTrustedWithOptions(options)
    }

    // MARK: - Automation (System Events)

    static var isAutomationGranted: Bool {
        if hasConfirmedAutomation { return true }
        let target = NSAppleEventDescriptor(bundleIdentifier: "com.apple.systemevents")
        guard let desc = target.aeDesc else { return false }
        let wildCard = AEEventClass(0x2A2A2A2A) // typeWildCard
        let status = AEDeterminePermissionToAutomateTarget(desc, wildCard, wildCard, false)
        if status == 0 { // noErr
            hasConfirmedAutomation = true
            return true
        }
        return false
    }

    @discardableResult
    static func requestAutomation() -> Bool {
        var error: NSDictionary?
        let script = NSAppleScript(source: "tell application \"System Events\" to return name")
        let result = script?.executeAndReturnError(&error)
        let ok = (error == nil && result != nil)
        if ok {
            hasConfirmedAutomation = true
        }
        return ok
    }

    // MARK: - Sequence

    /// Fire all three permission requests in sequence.
    static func requestAll() {
        _ = requestScreenRecording()
        _ = requestAccessibility()
        _ = requestAutomation()
    }

    // MARK: - Settings URLs

    static func openURL(_ string: String) {
        if let url = URL(string: string) {
            NSWorkspace.shared.open(url)
        }
    }

    static func openScreenRecordingSettings() {
        openURL("x-apple.systempreferences:com.apple.preference.security?Privacy_ScreenCapture")
    }

    static func openAccessibilitySettings() {
        openURL("x-apple.systempreferences:com.apple.preference.security?Privacy_Accessibility")
    }

    static func openAutomationSettings() {
        openURL("x-apple.systempreferences:com.apple.preference.security?Privacy_Automation")
    }

    /// Open Privacy & Security settings for any permission that is still missing.
    static func openSystemSettingsForMissing() {
        let screenMissing = !isScreenRecordingGranted
        let axMissing = !isAccessibilityGranted
        let autoMissing = !isAutomationGranted

        if screenMissing {
            openScreenRecordingSettings()
            if axMissing {
                DispatchQueue.main.asyncAfter(deadline: .now() + 1.0) {
                    openAccessibilitySettings()
                }
            }
        } else if axMissing {
            openAccessibilitySettings()
        } else if autoMissing {
            openAutomationSettings()
        } else {
            openURL("x-apple.systempreferences:com.apple.preference.security")
        }
    }
}

// MARK: - Permissions Window UI

struct PermissionsView: View {
    let onClose: () -> Void

    @State private var screenGranted: Bool = Permissions.isScreenRecordingGranted
    @State private var axGranted: Bool = Permissions.isAccessibilityGranted
    @State private var autoGranted: Bool = Permissions.isAutomationGranted

    var allGranted: Bool {
        screenGranted && axGranted && autoGranted
    }

    var body: some View {
        VStack(spacing: 20) {
            // Header
            HStack(spacing: 14) {
                Image(systemName: "lock.shield.fill")
                    .resizable()
                    .aspectRatio(contentMode: .fit)
                    .frame(width: 44, height: 44)
                    .foregroundColor(.accentColor)
                VStack(alignment: .leading, spacing: 4) {
                    Text("Grant Permissions")
                        .font(.headline)
                    Text("Viga needs these permissions to stream your display, receive remote control input, and forward system shortcuts.")
                        .font(.subheadline)
                        .foregroundColor(.secondary)
                }
            }
            .frame(maxWidth: .infinity, alignment: .leading)

            Divider()

            // Permissions list
            VStack(spacing: 14) {
                permissionRow(
                    title: "Screen Recording",
                    description: "Captures and streams the display to remote clients.",
                    granted: screenGranted,
                    openSettings: { Permissions.openScreenRecordingSettings() }
                )

                Divider()

                permissionRow(
                    title: "Accessibility",
                    description: "Injects remote keyboard and mouse input.",
                    granted: axGranted,
                    openSettings: { Permissions.openAccessibilitySettings() }
                )

                Divider()

                permissionRow(
                    title: "System Events Automation",
                    description: "Controls System Events for shortcut forwarding and clipboard actions.",
                    granted: autoGranted,
                    openSettings: { Permissions.openAutomationSettings() }
                )
            }
            .padding(.vertical, 4)

            Divider()

            // Footer
            HStack(spacing: 12) {
                Button("Open System Settings") {
                    Permissions.openSystemSettingsForMissing()
                    scheduleRechecks()
                }
                .help("Opens macOS Privacy & Security settings for any missing permissions.")

                Spacer()

                Button("Request all") {
                    requestAll()
                }
                .keyboardShortcut(.defaultAction)
                .disabled(allGranted)
                .help("Triggers Screen Recording, Accessibility, and Automation permission prompts in sequence.")

                Button("Done") {
                    onClose()
                }
                .keyboardShortcut(.cancelAction)
            }
        }
        .padding(20)
        .frame(width: 520)
        .onAppear {
            refresh()
        }
        .onReceive(Timer.publish(every: 2.0, on: .main, in: .common).autoconnect()) { _ in
            refresh()
        }
    }

    @ViewBuilder
    private func permissionRow(
        title: String,
        description: String,
        granted: Bool,
        openSettings: @escaping () -> Void
    ) -> some View {
        HStack(alignment: .top, spacing: 12) {
            Image(systemName: granted ? "checkmark.circle.fill" : "xmark.circle.fill")
                .foregroundColor(granted ? .green : .red)
                .font(.title3)
                .frame(width: 20)
                .padding(.top, 2)

            VStack(alignment: .leading, spacing: 2) {
                HStack(spacing: 6) {
                    Text(title)
                        .fontWeight(.medium)
                    Text(granted ? "— Granted" : "— Missing")
                        .font(.caption)
                        .foregroundColor(granted ? .green : .secondary)
                }
                Text(description)
                    .font(.caption)
                    .foregroundColor(.secondary)
            }

            Spacer()

            if !granted {
                Button("Open Settings…") {
                    openSettings()
                    scheduleRechecks()
                }
                .font(.caption)
            }
        }
    }

    private func refresh() {
        screenGranted = Permissions.isScreenRecordingGranted
        axGranted = Permissions.isAccessibilityGranted
        autoGranted = Permissions.isAutomationGranted
    }

    private func requestAll() {
        DispatchQueue.global(qos: .userInitiated).async {
            Permissions.requestAll()
            DispatchQueue.main.async {
                self.refresh()
                self.scheduleRechecks()
            }
        }
    }

    private func scheduleRechecks() {
        for delay in [1.0, 2.0, 4.0, 7.0] {
            DispatchQueue.main.asyncAfter(deadline: .now() + delay) {
                self.refresh()
            }
        }
    }
}

// MARK: - Permissions Window Controller

final class PermissionsWindowController: NSWindowController, NSWindowDelegate {
    private let onClose: () -> Void

    init(onClose: @escaping () -> Void) {
        self.onClose = onClose
        let window = NSWindow(
            contentRect: NSRect(x: 0, y: 0, width: 520, height: 360),
            styleMask: [.titled, .closable],
            backing: .buffered,
            defer: false
        )
        window.title = "Viga Permissions"
        window.isReleasedWhenClosed = false
        window.center()
        super.init(window: window)
        window.delegate = self
        window.contentViewController = NSHostingController(rootView: PermissionsView(onClose: { [weak self] in
            self?.window?.close()
        }))
    }

    @available(*, unavailable)
    required init?(coder: NSCoder) { fatalError("not supported") }

    func show() {
        NSApp.setActivationPolicy(.regular)
        NSApp.activate(ignoringOtherApps: true)
        window?.makeKeyAndOrderFront(nil)
    }

    func windowWillClose(_ notification: Notification) {
        NSApp.setActivationPolicy(.accessory)
        onClose()
    }
}
