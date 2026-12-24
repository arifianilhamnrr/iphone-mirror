import AppKit
import CryptoKit
import Network
import SwiftUI

private enum AppInfo {
    static let version = Bundle.main.object(forInfoDictionaryKey: "CFBundleShortVersionString") as? String ?? "1.0.1"
    static let build = Bundle.main.object(forInfoDictionaryKey: "CFBundleVersion") as? String ?? "1"
    static let buildNumber = Int(build) ?? 1
    static let isBeta = buildNumber > 1 || version.lowercased().contains("beta")

    static var label: String {
        if !isBeta {
            return "v\(version)"
        }
        let base = version.lowercased().contains("beta") ? version : "\(version)-beta"
        return "v\(base) (build \(build))"
    }

    static func parseSemver(_ tag: String) -> [Int] {
        let cleaned = tag
            .trimmingCharacters(in: .whitespacesAndNewlines)
            .replacingOccurrences(of: "^v", with: "", options: .regularExpression)
            .split(separator: "-", maxSplits: 1)
            .first
            .map(String.init) ?? ""
        return cleaned.split(separator: ".").prefix(3).map { Int($0) ?? 0 }
    }

    static func isNewerVersion(remoteTag: String, than localVersion: String, localIsBeta: Bool) -> Bool {
        let remoteParts = parseSemver(remoteTag)
        let localParts = parseSemver(localVersion)
        let count = max(remoteParts.count, localParts.count, 3)
        for i in 0..<count {
            let r = i < remoteParts.count ? remoteParts[i] : 0
            let l = i < localParts.count ? localParts[i] : 0
            if r != l {
                return r > l
            }
        }
        let remoteIsPrerelease = remoteTag.lowercased().contains("beta")
            || remoteTag.lowercased().contains("alpha")
            || remoteTag.lowercased().contains("rc")
        return localIsBeta && !remoteIsPrerelease
    }

    static var currentArch: String {
        #if arch(arm64)
        return "arm64"
        #else
        return "x86_64"
        #endif
    }
}

struct GitHubReleaseAsset: Decodable, Equatable {
    let name: String
    let browser_download_url: String
    let digest: String?
}

struct GitHubRelease: Decodable {
    let tag_name: String
    let name: String?
    let html_url: String
    let assets: [GitHubReleaseAsset]?
}

struct AvailableUpdate: Equatable {
    let version: String
    let url: URL
    let assets: [GitHubReleaseAsset]
}

struct Device: Codable, Identifiable, Hashable {
    let udid: String
    let connection_type: ConnectionType
    let device_id: UInt32
    let host: String?
    let port: UInt16?
    let name: String?
    let model: String?
    let platform: String?

    var id: String { "\(platform ?? "ios")-\(udid)-\(connection_type.id)" }
    var isRemote: Bool { host != nil && port != nil }
    var isAndroid: Bool { platform == "android" }

    private static func isUUIDLike(_ value: String) -> Bool {
        let stripped = value.replacingOccurrences(of: "-", with: "").replacingOccurrences(of: ":", with: "")
        return stripped.count >= 16 && stripped.allSatisfy { $0.isHexDigit }
    }

    var resolvedUserName: String {
        if let name = name?.trimmingCharacters(in: .whitespacesAndNewlines),
           !name.isEmpty,
           !Self.isUUIDLike(name) {
            return name
        }
        if let host = host?.trimmingCharacters(in: CharacterSet(charactersIn: ".")) {
            let shortHost = host.hasSuffix(".local") ? String(host.dropLast(6)) : host
            if !shortHost.isEmpty, !Self.isUUIDLike(shortHost) {
                return shortHost
            }
        }
        let base = isAndroid ? "Android" : "iPhone"
        return connection_type == .usb ? "\(base) (USB)" : "\(base) (Wi-Fi)"
    }

    var displayName: String {
        if let model = model, !model.isEmpty {
            return "\(resolvedUserName) · \(model)"
        }
        return resolvedUserName
    }
}

struct NearbyDevice: Identifiable, Hashable {
    let name: String
    let service: String
    var id: String { "\(service)-\(name)" }

    var displayName: String {
        let compact = name.replacingOccurrences(of: "-", with: "")
        if compact.count >= 24 && compact.allSatisfy({ $0.isHexDigit }) {
            return "Nearby iPhone"
        }
        return name
    }
}

enum ConnectionType: Codable, Hashable {
    case usb
    case network
    case unknown(String)

    var id: String {
        switch self {
        case .usb: return "usb"
        case .network: return "network"
        case .unknown(let value): return value
        }
    }

    var label: String {
        switch self {
        case .usb: return "USB"
        case .network: return "Wi-Fi"
        case .unknown: return "Other"
        }
    }

    init(from decoder: Decoder) throws {
        let container = try decoder.singleValueContainer()
        if let value = try? container.decode(String.self) {
            self = value == "usb" ? .usb : value == "network" ? .network : .unknown(value)
            return
        }
        let object = try container.decode([String: String].self)
        self = .unknown(object["unknown"] ?? "unknown")
    }

    func encode(to encoder: Encoder) throws {
        var container = encoder.singleValueContainer()
        try container.encode(id)
    }
}

private enum TransportMode: String, CaseIterable, Identifiable {
    case auto
    case usb
    case wifi
    case airplay

    var id: String { rawValue }

    var title: String {
        switch self {
        case .auto: return "Auto"
        case .usb: return "USB"
        case .wifi: return "Wi-Fi"
        case .airplay: return "AirPlay"
        }
    }

    var icon: String {
        switch self {
        case .auto: return "sparkles"
        case .usb: return "cable.connector"
        case .wifi: return "wifi"
        case .airplay: return "airplayvideo"
        }
    }
}

@MainActor
final class LauncherModel: ObservableObject {
    @Published var devices: [Device] = []
    @Published var selectedID: String?
    @Published var isScanning = false
    @Published var isManualScanning = false
    @Published var isPairing = false
    @Published var pairingStatus: String?
    @Published var nearbyDevices: [NearbyDevice] = []
    @Published var bonjourScanning = false
    @Published var error: String?
    @Published var backendRunning = false
    @Published var availableUpdate: AvailableUpdate?
    @Published var updateDismissed = false
    @Published var isCheckingUpdates = false
    @Published var isInstallingUpdate = false
    @Published var updateFailed = false
    @Published var updateStatusMessage: String?

    @Published var showNotificationsPanel = false
    @Published var bleAncsState: BleAncsState = .disabled
    @Published var notificationsAuthorized = false
    @Published var notificationsPaused = false
    @Published var unreadNotificationCount = 0
    @Published var notificationHistory: [IosNotificationPayload] = []
    @Published var relayPort: UInt16 = 48125
    @Published var relayToken: String?
    @Published var relayLanURL: String?
    @Published var explicitQuit = false

    @AppStorage("transport") var transport = "auto"
    @AppStorage("autoRotate") var autoRotate = true
    @AppStorage("autoConnect") var autoConnect = false
    @AppStorage("autoCheckUpdates") var autoCheckUpdates = true
    @AppStorage("streamBitrate") var streamBitrate = "auto"
    @AppStorage("airplayResolution") var airplayResolution = "1080p"
    @AppStorage("airplayFps") var airplayFps = 60
    @AppStorage("notificationsEnabled") var notificationsEnabled = true
    @AppStorage("keepInMenuBar") var keepInMenuBar = true
    @AppStorage("muteWhileMirroring") var muteWhileMirroring = true
    @AppStorage("hideNotificationPreviews") var hideNotificationPreviews = false
    @AppStorage("relayEnabled") var relayEnabled = false
    @AppStorage("mutedBundleIDs") var mutedBundleIDsRaw = ""
    @AppStorage("showMirrorToolbar") var showMirrorToolbar = true
    @AppStorage("glassQuality") var glassQuality = "full"

    private var backend: Process?
    private var scanTask: Task<Void, Never>?
    private var didAutoConnect = false
    private var browsers: [NWBrowser] = []
    private var nearbyByService: [String: Set<String>] = [:]
    private var notificationManager: MacNotificationManager?
    private var bleAncsClient: CoreBluetoothAncsClient?
    private var daemonBridge: NotificationDaemonBridge?
    private let menuBarController = MenuBarController()
    private var pendingLaunchBundleID: String?

    var backendURL: URL {
        Bundle.main.bundleURL.appendingPathComponent(
            "Contents/Helpers/iPhone Mirror Stream.app/Contents/MacOS/iphone-mirror-backend"
        )
    }

    var usbDevice: Device? {
        if let selected, selected.connection_type == .usb {
            return selected
        }
        return devices.first(where: { $0.connection_type == .usb })
    }

    var filteredDevices: [Device] {
        let matches = devices.filter { device in
            transport == "auto"
                || transport == "airplay"
                || (transport == "usb" && device.connection_type == .usb)
                || (transport == "wifi" && device.connection_type == .network)
        }
        var seenUDIDs = Set<String>()
        var seenHosts = Set<String>()
        var seenNames = Set<String>()
        return matches.filter { device in
            let hostKey = device.host?
                .trimmingCharacters(in: CharacterSet(charactersIn: "."))
                .lowercased()
            let nameKey = "\(device.platform ?? "ios"):\(device.resolvedUserName.lowercased())"

            if seenUDIDs.contains(device.udid) {
                return false
            }
            if let hostKey, !hostKey.isEmpty, seenHosts.contains(hostKey) {
                return false
            }
            if (transport == "auto" || transport == "airplay"), seenNames.contains(nameKey) {
                return false
            }
            seenUDIDs.insert(device.udid)
            if let hostKey, !hostKey.isEmpty {
                seenHosts.insert(hostKey)
            }
            seenNames.insert(nameKey)
            return true
        }
    }

    var uniqueNearbyDevices: [NearbyDevice] {
        var seen = Set<String>()
        return nearbyDevices.filter { item in
            let key = item.displayName.lowercased()
            if seen.contains(key) {
                return false
            }
            seen.insert(key)
            return true
        }
    }

    var selected: Device? {
        filteredDevices.first(where: { $0.id == selectedID }) ?? filteredDevices.first
    }

    var canStart: Bool {
        transport == "airplay" || selected != nil
    }

    func start() {
        setupNotificationsAndMenuBar()
        guard scanTask == nil else { return }
        startBonjourScanning()
        if autoCheckUpdates {
            Task { await checkForUpdates(silent: true) }
        }
        scanTask = Task {
            while !Task.isCancelled {
                await scan(manual: false)
                try? await Task.sleep(nanoseconds: 4_000_000_000)
            }
        }
    }

    private func setupNotificationsAndMenuBar() {
        if notificationManager == nil {
            let mgr = MacNotificationManager()
            mgr.onAuthorizationUpdated = { [weak self] granted, _ in
                self?.notificationsAuthorized = granted
            }
            mgr.onPerformAncsAction = { [weak self] uid, positive in
                self?.daemonBridge?.sendPerformAction(uid: uid, positive: positive)
            }
            mgr.onOpenBundleInMirror = { [weak self] bundleID in
                self?.openBundleInMirror(bundleID)
            }
            mgr.configureAndRequestAuthorization()
            notificationManager = mgr
        }

        if daemonBridge == nil {
            let bridge = NotificationDaemonBridge(backendURL: backendURL)
            bridge.onWriteControlPoint = { [weak self] data in
                self?.bleAncsClient?.writeControlPoint(data)
            }
            bridge.onDeliverNotification = { [weak self] notif in
                guard let self else { return }
                self.recordNotification(notif)
                if !self.notificationsPaused {
                    self.notificationManager?.deliver(notif)
                }
            }
            bridge.onRecordHistoryOnly = { [weak self] notif in
                self?.recordNotification(notif)
            }
            bridge.onRetractNotification = { [weak self] uid in
                self?.notificationManager?.retract(uid: uid)
                self?.notificationHistory.removeAll { $0.uid == uid }
                self?.menuBarController.rebuildMenu()
            }
            bridge.onRelayReady = { [weak self] port, token, lanUrl in
                self?.relayPort = port
                self?.relayToken = token
                self?.relayLanURL = lanUrl
            }
            bridge.start()
            daemonBridge = bridge
        }

        if bleAncsClient == nil {
            let ble = CoreBluetoothAncsClient()
            ble.onStateChanged = { [weak self] state in
                self?.bleAncsState = state
                self?.menuBarController.rebuildMenu()
            }
            ble.onConnected = { [weak self] name in
                self?.daemonBridge?.sendBleConnected(name: name)
            }
            ble.onDisconnected = { [weak self] reason in
                self?.daemonBridge?.sendBleDisconnected(reason: reason)
            }
            ble.onNotificationSourceData = { [weak self] data in
                self?.daemonBridge?.sendBleNotificationSource(data)
            }
            ble.onDataSourceData = { [weak self] data in
                self?.daemonBridge?.sendBleDataSource(data)
            }
            bleAncsClient = ble
        }

        syncNotificationSettings()
        if notificationsEnabled {
            bleAncsClient?.start()
        }
        menuBarController.setup(model: self) { [weak self] in
            self?.presentMainWindow()
        }
    }

    private func recordNotification(_ notif: IosNotificationPayload) {
        notificationHistory.removeAll { $0.uid == notif.uid }
        notificationHistory.insert(notif, at: 0)
        if notificationHistory.count > 100 {
            notificationHistory = Array(notificationHistory.prefix(100))
        }
        unreadNotificationCount = min(unreadNotificationCount + 1, 99)
        menuBarController.rebuildMenu()
    }

    func handleNotificationsEnabledChanged() {
        syncNotificationSettings()
        if notificationsEnabled {
            bleAncsClient?.start()
        } else {
            bleAncsClient?.stop()
        }
    }

    func reconnectBleAncs() {
        if notificationsEnabled {
            bleAncsClient?.reconnect()
        }
    }

    func sendTestNotification() {
        daemonBridge?.sendTestNotification()
    }

    func dismissNotification(_ notif: IosNotificationPayload) {
        notificationManager?.retract(uid: notif.uid)
        daemonBridge?.sendPerformAction(uid: notif.uid, positive: false)
        notificationHistory.removeAll { $0.uid == notif.uid }
        menuBarController.rebuildMenu()
    }

    func syncNotificationSettings() {
        let muted = mutedBundleIDsRaw
            .split(separator: ",")
            .map { $0.trimmingCharacters(in: .whitespacesAndNewlines) }
            .filter { !$0.isEmpty }
        let payload = NotificationSettingsPayload(
            enabled: notificationsEnabled && !notificationsPaused,
            keep_in_menu_bar: keepInMenuBar,
            mute_while_mirroring: muteWhileMirroring,
            hide_previews: hideNotificationPreviews,
            muted_bundle_ids: muted,
            relay_enabled: relayEnabled,
            relay_port: relayPort,
            relay_token: relayToken ?? ""
        )
        daemonBridge?.sendUpdateSettings(payload)
        if keepInMenuBar {
            menuBarController.setup(model: self) { [weak self] in
                self?.presentMainWindow()
            }
        } else {
            menuBarController.tearDown()
        }
    }

    func openBundleInMirror(_ bundleID: String) {
        if backendRunning {
            NSApp.activate(ignoringOtherApps: true)
            let exec = backendURL
            let udid = selected?.udid
            Task.detached(priority: .userInitiated) {
                let proc = Process()
                proc.executableURL = exec
                proc.arguments = udid != nil
                    ? ["launch-app", "--udid", udid!, bundleID]
                    : ["launch-app", bundleID]
                proc.standardOutput = FileHandle.nullDevice
                proc.standardError = FileHandle.nullDevice
                try? proc.run()
            }
            return
        }
        pendingLaunchBundleID = bundleID
        if canStart {
            connect()
        } else {
            presentMainWindow()
        }
    }

    func syncAppIcons() async {
        let exec = backendURL
        let udid = selected?.udid
        await Task.detached(priority: .utility) {
            let proc = Process()
            proc.executableURL = exec
            proc.arguments = udid != nil ? ["fetch-icons", "--udid", udid!] : ["fetch-icons"]
            proc.standardOutput = FileHandle.nullDevice
            proc.standardError = FileHandle.nullDevice
            try? proc.run()
            proc.waitUntilExit()
        }.value
    }

    func presentMainWindow() {
        Self.showLauncher()
        for win in NSApp.windows where win.canBecomeMain {
            win.makeKeyAndOrderFront(nil)
        }
    }

    func prepareForExplicitQuit() {
        explicitQuit = true
        bleAncsClient?.stop()
        daemonBridge?.stop()
    }

    func checkForUpdates(silent: Bool = false) async {
        guard !isCheckingUpdates, !isInstallingUpdate else { return }
        isCheckingUpdates = true
        updateFailed = false
        defer { isCheckingUpdates = false }
        if !silent {
            updateStatusMessage = "Checking GitHub releases…"
        }

        guard let url = URL(string: "https://api.github.com/repos/arifianilhamnrr/iphone-mirror/releases/latest") else {
            if !silent { updateStatusMessage = "Invalid update URL." }
            return
        }

        var request = URLRequest(url: url, cachePolicy: .reloadIgnoringLocalCacheData, timeoutInterval: 10)
        request.setValue("application/vnd.github+json", forHTTPHeaderField: "Accept")
        request.setValue("iPhone-Mirror/\(AppInfo.version)", forHTTPHeaderField: "User-Agent")

        do {
            let (data, response) = try await fetchData(for: request)
            if let http = response as? HTTPURLResponse, http.statusCode != 200 {
                if !silent {
                    updateStatusMessage = "Could not check updates (HTTP \(http.statusCode))."
                }
                return
            }
            let release = try JSONDecoder().decode(GitHubRelease.self, from: data)
            let remoteVersion = release.tag_name.trimmingCharacters(in: CharacterSet(charactersIn: "vV "))
            if AppInfo.isNewerVersion(
                remoteTag: release.tag_name,
                than: AppInfo.version,
                localIsBeta: AppInfo.isBeta
            ), let htmlURL = URL(string: release.html_url) {
                availableUpdate = AvailableUpdate(
                    version: remoteVersion,
                    url: htmlURL,
                    assets: release.assets ?? []
                )
                updateDismissed = false
                updateStatusMessage = "Update available: v\(remoteVersion)"
            } else {
                availableUpdate = nil
                if !silent {
                    updateStatusMessage = "You’re up to date (\(AppInfo.label))."
                }
            }
        } catch {
            if !silent {
                updateStatusMessage = "Update check failed. Check your internet connection."
            }
        }
    }

    func openUpdateDownload() {
        guard let url = availableUpdate?.url else { return }
        NSWorkspace.shared.open(url)
    }

    func installAvailableUpdate() async {
        guard !isInstallingUpdate, !isCheckingUpdates, let update = availableUpdate else { return }
        let currentAppURL = Bundle.main.bundleURL
        guard currentAppURL.pathExtension == "app" else {
            updateFailed = true
            updateStatusMessage = "Auto-update requires running iPhone Mirror.app bundle."
            return
        }
        if currentAppURL.path.hasPrefix("/Volumes/") {
            updateFailed = true
            updateStatusMessage = "Move iPhone Mirror.app to Applications before updating."
            return
        }

        guard let (mainAsset, checksumAsset) = Self.selectMacOSAssets(from: update.assets) else {
            updateFailed = true
            updateStatusMessage = "No compatible macOS package in release v\(update.version)."
            return
        }
        guard let assetURL = URL(string: mainAsset.browser_download_url) else {
            updateFailed = true
            updateStatusMessage = "Invalid release asset URL."
            return
        }

        isInstallingUpdate = true
        updateFailed = false
        defer { isInstallingUpdate = false }

        let tempDir = FileManager.default.temporaryDirectory
            .appendingPathComponent("iphone-mirror-update-\(UUID().uuidString)", isDirectory: true)
        var keepTempForRelaunch = false
        defer {
            if !keepTempForRelaunch {
                try? FileManager.default.removeItem(at: tempDir)
            }
        }

        do {
            try FileManager.default.createDirectory(at: tempDir, withIntermediateDirectories: true)

            updateStatusMessage = "Downloading v\(update.version)…"
            let downloadedArchive = tempDir.appendingPathComponent(mainAsset.name)
            var dlRequest = URLRequest(url: assetURL, cachePolicy: .reloadIgnoringLocalCacheData, timeoutInterval: 300)
            dlRequest.setValue("iPhone-Mirror/\(AppInfo.version)", forHTTPHeaderField: "User-Agent")
            try await downloadFile(for: dlRequest, to: downloadedArchive)

            var checksumsText: String?
            if let checksumAsset, let sumURL = URL(string: checksumAsset.browser_download_url) {
                var sumReq = URLRequest(url: sumURL, cachePolicy: .reloadIgnoringLocalCacheData, timeoutInterval: 20)
                sumReq.setValue("iPhone-Mirror/\(AppInfo.version)", forHTTPHeaderField: "User-Agent")
                if let (sumData, sumResp) = try? await fetchData(for: sumReq),
                   let http = sumResp as? HTTPURLResponse, http.statusCode == 200 {
                    checksumsText = String(data: sumData, encoding: .utf8)
                }
            }

            updateStatusMessage = "Verifying SHA-256…"
            let actualSHA = try await Self.computeSHA256Hex(fileURL: downloadedArchive)
            try Self.verifyMacOSSHA256(
                actualHex: actualSHA,
                asset: mainAsset,
                checksumsText: checksumsText
            )

            updateStatusMessage = "Extracting update…"
            let extractDir = tempDir.appendingPathComponent("extracted", isDirectory: true)
            try FileManager.default.createDirectory(at: extractDir, withIntermediateDirectories: true)
            let newAppURL = try await Self.extractMacOSAppBundle(
                archiveURL: downloadedArchive,
                extractDir: extractDir
            )

            _ = try? await Self.runProcess(
                "/usr/bin/xattr",
                arguments: ["-dr", "com.apple.quarantine", newAppURL.path]
            )
            let (csCode, csOutput) = try await Self.runProcess(
                "/usr/bin/codesign",
                arguments: ["--verify", "--deep", "--strict", newAppURL.path]
            )
            guard csCode == 0 else {
                throw NSError(
                    domain: "iPhoneMirrorUpdater",
                    code: Int(csCode),
                    userInfo: [NSLocalizedDescriptionKey: "Bundle signature check failed: \(csOutput)"]
                )
            }

            updateStatusMessage = "Installing & restarting…"
            let scriptURL = tempDir.appendingPathComponent("apply_update.sh")
            let scriptBody = """
            #!/bin/sh
            set -e
            PID="$1"
            NEW_APP="$2"
            CUR_APP="$3"
            WORK_DIR="$4"
            BAK_APP="${CUR_APP}.update-bak"
            i=0
            while kill -0 "$PID" 2>/dev/null && [ "$i" -lt 75 ]; do
              sleep 0.2
              i=$((i + 1))
            done
            rm -rf "$BAK_APP"
            if [ -e "$CUR_APP" ]; then
              mv "$CUR_APP" "$BAK_APP"
            fi
            if ! mv "$NEW_APP" "$CUR_APP"; then
              if [ -e "$BAK_APP" ]; then
                mv "$BAK_APP" "$CUR_APP" || true
              fi
              exit 1
            fi
            rm -rf "$BAK_APP"
            /usr/bin/open -n "$CUR_APP"
            rm -rf "$WORK_DIR"
            """
            try scriptBody.write(to: scriptURL, atomically: true, encoding: .utf8)
            try FileManager.default.setAttributes([.posixPermissions: 0o700], ofItemAtPath: scriptURL.path)

            let pidArg = "\(ProcessInfo.processInfo.processIdentifier)"
            let parentWritable = FileManager.default.isWritableFile(
                atPath: currentAppURL.deletingLastPathComponent().path
            )
            if parentWritable {
                let proc = Process()
                proc.executableURL = URL(fileURLWithPath: "/bin/sh")
                proc.arguments = [scriptURL.path, pidArg, newAppURL.path, currentAppURL.path, tempDir.path]
                proc.standardInput = FileHandle.nullDevice
                proc.standardOutput = FileHandle.nullDevice
                proc.standardError = FileHandle.nullDevice
                try proc.run()
            } else {
                let cmd = [scriptURL.path, pidArg, newAppURL.path, currentAppURL.path, tempDir.path]
                    .map(Self.shellQuote)
                    .joined(separator: " ")
                let shellLine = "nohup /bin/sh \(cmd) >/dev/null 2>&1 &"
                let escaped = shellLine
                    .replacingOccurrences(of: "\\", with: "\\\\")
                    .replacingOccurrences(of: "\"", with: "\\\"")
                guard let appleScript = NSAppleScript(
                    source: "do shell script \"\(escaped)\" with administrator privileges"
                ) else {
                    throw NSError(
                        domain: "iPhoneMirrorUpdater",
                        code: 1,
                        userInfo: [NSLocalizedDescriptionKey: "Failed to initialize administrator prompt."]
                    )
                }
                var scriptError: NSDictionary?
                appleScript.executeAndReturnError(&scriptError)
                if let scriptError {
                    let msg = (scriptError[NSAppleScript.errorMessage] as? String)
                        ?? "Administrator permission is required to update Applications."
                    throw NSError(
                        domain: "iPhoneMirrorUpdater",
                        code: 1,
                        userInfo: [NSLocalizedDescriptionKey: msg]
                    )
                }
            }

            keepTempForRelaunch = true
            if backendRunning {
                disconnect()
            }
            prepareForExplicitQuit()
            NSApp.terminate(nil)
        } catch {
            updateFailed = true
            updateStatusMessage = error.localizedDescription
        }
    }

    private nonisolated static func shellQuote(_ value: String) -> String {
        "'" + value.replacingOccurrences(of: "'", with: "'\\''") + "'"
    }

    private nonisolated static func selectMacOSAssets(
        from assets: [GitHubReleaseAsset]
    ) -> (GitHubReleaseAsset, GitHubReleaseAsset?)? {
        let checksumAsset = assets.first { $0.name.caseInsensitiveCompare("SHA256SUMS.txt") == .orderedSame }
            ?? assets.first {
                let lower = $0.name.lowercased()
                return lower.hasPrefix("sha256sums") && lower.contains("macos")
            }

        let arch = AppInfo.currentArch.lowercased()
        let isMacAsset: (GitHubReleaseAsset) -> Bool = { asset in
            asset.name.lowercased().contains("macos")
        }
        let matchesArch: (GitHubReleaseAsset, String) -> Bool = { asset, needle in
            asset.name.lowercased().contains(needle)
        }

        let zips = assets.filter { isMacAsset($0) && $0.name.lowercased().hasSuffix(".zip") }
        if let preferredZip = zips.first(where: { matchesArch($0, arch) })
            ?? zips.first(where: { matchesArch($0, "universal") })
            ?? zips.first(where: { matchesArch($0, "x86_64") })
            ?? zips.first {
            return (preferredZip, checksumAsset)
        }

        let dmgs = assets.filter { isMacAsset($0) && $0.name.lowercased().hasSuffix(".dmg") }
        if let preferredDmg = dmgs.first(where: { matchesArch($0, arch) })
            ?? dmgs.first(where: { matchesArch($0, "universal") })
            ?? dmgs.first(where: { matchesArch($0, "x86_64") })
            ?? dmgs.first {
            return (preferredDmg, checksumAsset)
        }

        return nil
    }

    private nonisolated static func computeSHA256Hex(fileURL: URL) async throws -> String {
        try await Task.detached(priority: .userInitiated) {
            let handle = try FileHandle(forReadingFrom: fileURL)
            defer { try? handle.close() }
            var hasher = SHA256()
            while true {
                let chunk = autoreleasepool {
                    handle.readData(ofLength: 64 * 1024)
                }
                if chunk.isEmpty { break }
                hasher.update(data: chunk)
            }
            let digest = hasher.finalize()
            return digest.map { String(format: "%02x", $0) }.joined()
        }.value
    }

    private nonisolated static func verifyMacOSSHA256(
        actualHex: String,
        asset: GitHubReleaseAsset,
        checksumsText: String?
    ) throws {
        let actual = actualHex.lowercased()
        var verifiedSources = 0

        if let rawDigest = asset.digest?.trimmingCharacters(in: .whitespacesAndNewlines) {
            let lowerDigest = rawDigest.lowercased()
            if lowerDigest.hasPrefix("sha256:") {
                let expected = String(lowerDigest.dropFirst("sha256:".count))
                if expected.count == 64 {
                    guard actual == expected else {
                        throw NSError(
                            domain: "iPhoneMirrorUpdater",
                            code: 2,
                            userInfo: [NSLocalizedDescriptionKey: "SHA-256 verification failed for \(asset.name)."]
                        )
                    }
                    verifiedSources += 1
                }
            }
        }

        if let checksumsText {
            for line in checksumsText.split(whereSeparator: \.isNewline) {
                let trimmed = line.trimmingCharacters(in: .whitespaces)
                if trimmed.isEmpty || trimmed.hasPrefix("#") { continue }
                let parts = trimmed.split(maxSplits: 1, omittingEmptySubsequences: true, whereSeparator: \.isWhitespace)
                guard parts.count == 2 else { continue }
                let expected = String(parts[0]).lowercased()
                let rawName = String(parts[1]).trimmingCharacters(in: CharacterSet(charactersIn: "* "))
                let fileName = (rawName as NSString).lastPathComponent
                if fileName == asset.name {
                    guard actual == expected else {
                        throw NSError(
                            domain: "iPhoneMirrorUpdater",
                            code: 2,
                            userInfo: [NSLocalizedDescriptionKey: "SHA256SUMS mismatch for \(asset.name)."]
                        )
                    }
                    verifiedSources += 1
                }
            }
        }

        if verifiedSources == 0 {
            throw NSError(
                domain: "iPhoneMirrorUpdater",
                code: 3,
                userInfo: [NSLocalizedDescriptionKey: "Release missing SHA-256 checksum for \(asset.name)."]
            )
        }
    }

    private nonisolated static func extractMacOSAppBundle(
        archiveURL: URL,
        extractDir: URL
    ) async throws -> URL {
        let lowerName = archiveURL.lastPathComponent.lowercased()
        if lowerName.hasSuffix(".zip") {
            let (code, output) = try await runProcess(
                "/usr/bin/ditto",
                arguments: ["-x", "-k", archiveURL.path, extractDir.path]
            )
            guard code == 0 else {
                throw NSError(
                    domain: "iPhoneMirrorUpdater",
                    code: Int(code),
                    userInfo: [NSLocalizedDescriptionKey: "Failed to unzip release archive: \(output)"]
                )
            }
            if let app = findAppBundle(in: extractDir) {
                return app
            }
            throw NSError(
                domain: "iPhoneMirrorUpdater",
                code: 4,
                userInfo: [NSLocalizedDescriptionKey: "Zip archive did not contain an .app bundle."]
            )
        } else if lowerName.hasSuffix(".dmg") {
            let mountDir = extractDir.appendingPathComponent("dmg-mount", isDirectory: true)
            try FileManager.default.createDirectory(at: mountDir, withIntermediateDirectories: true)
            let (attachCode, attachOut) = try await runProcess(
                "/usr/bin/hdiutil",
                arguments: ["attach", archiveURL.path, "-nobrowse", "-readonly", "-mountpoint", mountDir.path]
            )
            guard attachCode == 0 else {
                throw NSError(
                    domain: "iPhoneMirrorUpdater",
                    code: Int(attachCode),
                    userInfo: [NSLocalizedDescriptionKey: "Failed to mount DMG installer: \(attachOut)"]
                )
            }
            let appOut = extractDir.appendingPathComponent("iPhone Mirror.app", isDirectory: true)
            var copyResult: (Int32, String) = (1, "Missing .app bundle inside DMG")
            if let dmgApp = findAppBundle(in: mountDir) {
                copyResult = try await runProcess("/usr/bin/ditto", arguments: [dmgApp.path, appOut.path])
            }
            _ = try? await runProcess("/usr/bin/hdiutil", arguments: ["detach", mountDir.path, "-force"])
            guard copyResult.0 == 0 else {
                throw NSError(
                    domain: "iPhoneMirrorUpdater",
                    code: Int(copyResult.0),
                    userInfo: [NSLocalizedDescriptionKey: "Failed to copy app from DMG: \(copyResult.1)"]
                )
            }
            return appOut
        } else {
            throw NSError(
                domain: "iPhoneMirrorUpdater",
                code: 5,
                userInfo: [NSLocalizedDescriptionKey: "Unsupported package format: \(archiveURL.lastPathComponent)"]
            )
        }
    }

    private nonisolated static func findAppBundle(in dir: URL) -> URL? {
        guard let items = try? FileManager.default.contentsOfDirectory(
            at: dir,
            includingPropertiesForKeys: nil,
            options: [.skipsHiddenFiles]
        ) else {
            return nil
        }
        if let exact = items.first(where: { $0.lastPathComponent == "iPhone Mirror.app" }) {
            return exact
        }
        return items.first(where: { $0.pathExtension == "app" })
    }

    private nonisolated static func runProcess(
        _ executablePath: String,
        arguments: [String]
    ) async throws -> (Int32, String) {
        try await Task.detached(priority: .userInitiated) {
            let proc = Process()
            proc.executableURL = URL(fileURLWithPath: executablePath)
            proc.arguments = arguments
            let pipe = Pipe()
            proc.standardOutput = pipe
            proc.standardError = pipe
            try proc.run()
            let data = pipe.fileHandleForReading.readDataToEndOfFile()
            proc.waitUntilExit()
            let text = String(data: data, encoding: .utf8)?.trimmingCharacters(in: .whitespacesAndNewlines) ?? ""
            return (proc.terminationStatus, text)
        }.value
    }

    private func downloadFile(for request: URLRequest, to destinationURL: URL) async throws {
        try await withCheckedThrowingContinuation { (continuation: CheckedContinuation<Void, Error>) in
            URLSession.shared.downloadTask(with: request) { tempURL, response, error in
                if let error {
                    continuation.resume(throwing: error)
                    return
                }
                if let http = response as? HTTPURLResponse, http.statusCode != 200 {
                    continuation.resume(throwing: NSError(
                        domain: "iPhoneMirrorUpdater",
                        code: http.statusCode,
                        userInfo: [NSLocalizedDescriptionKey: "Download failed with HTTP \(http.statusCode)."]
                    ))
                    return
                }
                guard let tempURL else {
                    continuation.resume(throwing: URLError(.badServerResponse))
                    return
                }
                do {
                    if FileManager.default.fileExists(atPath: destinationURL.path) {
                        try FileManager.default.removeItem(at: destinationURL)
                    }
                    try FileManager.default.moveItem(at: tempURL, to: destinationURL)
                    continuation.resume()
                } catch {
                    continuation.resume(throwing: error)
                }
            }.resume()
        }
    }

    private func fetchData(for request: URLRequest) async throws -> (Data, URLResponse) {
        try await withCheckedThrowingContinuation { continuation in
            URLSession.shared.dataTask(with: request) { data, response, error in
                if let error {
                    continuation.resume(throwing: error)
                } else if let data, let response {
                    continuation.resume(returning: (data, response))
                } else {
                    continuation.resume(throwing: URLError(.badServerResponse))
                }
            }.resume()
        }
    }

    private func startBonjourScanning() {
        guard browsers.isEmpty else { return }
        bonjourScanning = true
        for service in ["_remotepairing._tcp", "_apple-mobdev2._tcp"] {
            let browser = NWBrowser(
                for: .bonjour(type: service, domain: nil),
                using: .tcp
            )
            browser.stateUpdateHandler = { [weak self] state in
                Task { @MainActor in
                    guard let self else { return }
                    if case .failed = state {
                        self.error = "Wi-Fi discovery stopped. Check Local Network access and try again."
                    }
                }
            }
            browser.browseResultsChangedHandler = { [weak self] results, _ in
                let names = Set(results.compactMap { result -> String? in
                    guard case .service(let name, _, _, _) = result.endpoint else { return nil }
                    return name
                })
                Task { @MainActor in
                    guard let self else { return }
                    self.nearbyByService[service] = names
                    self.nearbyDevices = self.nearbyByService
                        .flatMap { service, names in
                            names.map { NearbyDevice(name: $0, service: service) }
                        }
                        .sorted { $0.name.localizedStandardCompare($1.name) == .orderedAscending }
                }
            }
            browser.start(queue: .global(qos: .utility))
            browsers.append(browser)
        }
    }

    func scan(manual: Bool = false) async {
        if manual {
            isManualScanning = true
        }
        defer {
            if manual {
                isManualScanning = false
            }
        }
        let startedAt = Date()
        let executableURL = backendURL
        do {
            let scanned: [Device] = try await Task.detached(priority: .utility) {
                let process = Process()
                let pipe = Pipe()
                process.executableURL = executableURL
                process.arguments = ["devices", "--json"]
                process.standardOutput = pipe
                process.standardError = Pipe()
                try process.run()
                let data = pipe.fileHandleForReading.readDataToEndOfFile()
                process.waitUntilExit()
                guard process.terminationStatus == 0 else {
                    throw NSError(domain: "iPhoneMirror", code: Int(process.terminationStatus), userInfo: nil)
                }
                return try JSONDecoder().decode([Device].self, from: data)
                    .sorted { lhs, rhs in
                        if lhs.connection_type != rhs.connection_type {
                            return lhs.connection_type == .usb
                        }
                        if lhs.udid == rhs.udid {
                            return lhs.connection_type == .usb
                        }
                        return lhs.udid < rhs.udid
                    }
            }.value
            if manual {
                let elapsed = Date().timeIntervalSince(startedAt)
                if elapsed < 0.55 {
                    try? await Task.sleep(nanoseconds: UInt64((0.55 - elapsed) * 1_000_000_000))
                }
            }
            if scanned != devices {
                devices = scanned
            }
            error = nil
            if selectedID == nil || !filteredDevices.contains(where: { $0.id == selectedID }) {
                selectedID = filteredDevices.first?.id
            }
            if autoConnect, !didAutoConnect, transport != "airplay", selected != nil {
                didAutoConnect = true
                connect()
            }
        } catch {
            if !devices.isEmpty {
                devices = []
            }
            if transport != "airplay" {
                self.error = "Couldn’t scan for iPhones. Check that Apple Mobile Device services are running."
            }
        }
    }

    func pairWifi() async {
        guard !isPairing else { return }
        guard let usb = usbDevice else {
            self.error = "Connect your iPhone via USB cable first, then click Pair Wi-Fi."
            return
        }
        isPairing = true
        error = nil
        pairingStatus = "Pairing with \(usb.displayName) over USB…"
        defer { isPairing = false }

        let executableURL = backendURL
        let udid = usb.udid
        do {
            try await Task.detached(priority: .userInitiated) {
                let process = Process()
                let errPipe = Pipe()
                process.executableURL = executableURL
                process.arguments = ["pair", "--udid", udid]
                process.standardOutput = Pipe()
                process.standardError = errPipe
                try process.run()
                let errData = errPipe.fileHandleForReading.readDataToEndOfFile()
                process.waitUntilExit()
                guard process.terminationStatus == 0 else {
                    let msg = String(data: errData, encoding: .utf8)?
                        .trimmingCharacters(in: .whitespacesAndNewlines) ?? ""
                    throw NSError(
                        domain: "iPhoneMirrorPair",
                        code: Int(process.terminationStatus),
                        userInfo: [NSLocalizedDescriptionKey: msg.isEmpty ? "Pairing failed. Unlock iPhone and tap Trust if prompted." : msg]
                    )
                }
            }.value
            pairingStatus = "Wi-Fi paired! Direct Wi-Fi mirroring is ready."
            await scan(manual: false)
        } catch {
            pairingStatus = nil
            self.error = error.localizedDescription
        }
    }

    func connect() {
        guard backend == nil else { return }
        if transport != "airplay", selected == nil {
            return
        }

        let process = Process()
        process.executableURL = backendURL
        process.arguments = ["mirror"]
        var environment = ProcessInfo.processInfo.environment
        environment["IPHONE_MIRROR_SESSION_WORKER"] = "1"
        environment["IPHONE_MIRROR_AUTO_ROTATE"] = autoRotate ? "1" : "0"
        environment["IPHONE_MIRROR_STREAM_BITRATE"] = streamBitrate
        environment["IPHONE_MIRROR_AIRPLAY_RESOLUTION"] = airplayResolution
        environment["IPHONE_MIRROR_AIRPLAY_FPS"] = String(airplayFps)
        environment["IPHONE_MIRROR_SHOW_TOOLBAR"] = showMirrorToolbar ? "1" : "0"
        environment["IPHONE_MIRROR_GLASS"] = glassQuality
        if let pending = pendingLaunchBundleID, !pending.isEmpty {
            environment["IPHONE_MIRROR_LAUNCH_BUNDLE_ID"] = pending
            pendingLaunchBundleID = nil
        }

        if transport == "airplay" {
            environment["IPHONE_MIRROR_TRANSPORT"] = "airplay"
            if let device = selected {
                environment["IPHONE_MIRROR_UDID"] = device.udid
                if device.isRemote, let host = device.host, let port = device.port {
                    environment["IPHONE_MIRROR_WIFI_HOST"] = host
                    environment["IPHONE_MIRROR_WIFI_PORT"] = String(port)
                    environment["IPHONE_MIRROR_WIFI_NAME"] = device.name ?? device.udid
                    environment["IPHONE_MIRROR_WIFI_IDENTIFIER"] = device.udid
                }
            }
        } else if let device = selected {
            environment["IPHONE_MIRROR_UDID"] = device.udid
            environment["IPHONE_MIRROR_PLATFORM"] = device.isAndroid ? "android" : "ios"
            environment["IPHONE_MIRROR_TRANSPORT"] = device.connection_type == .network ? "wifi" : "usb"
            if device.isRemote, let host = device.host, let port = device.port {
                environment["IPHONE_MIRROR_WIFI_HOST"] = host
                environment["IPHONE_MIRROR_WIFI_PORT"] = String(port)
                environment["IPHONE_MIRROR_WIFI_NAME"] = device.name ?? device.udid
                environment["IPHONE_MIRROR_WIFI_IDENTIFIER"] = device.udid
            } else {
                environment.removeValue(forKey: "IPHONE_MIRROR_WIFI_HOST")
                environment.removeValue(forKey: "IPHONE_MIRROR_WIFI_PORT")
                environment.removeValue(forKey: "IPHONE_MIRROR_WIFI_NAME")
                environment.removeValue(forKey: "IPHONE_MIRROR_WIFI_IDENTIFIER")
            }
        }

        process.environment = environment
        let logURL = FileManager.default.temporaryDirectory
            .appendingPathComponent("iphone-mirror-backend.log")
        FileManager.default.createFile(atPath: logURL.path, contents: nil)
        if let handle = try? FileHandle(forWritingTo: logURL) {
            process.standardOutput = handle
            process.standardError = handle
        }
        process.terminationHandler = { [weak self] process in
            Task { @MainActor in
                self?.backend = nil
                self?.backendRunning = false
                self?.daemonBridge?.sendSetMirrorActive(false)
                self?.menuBarController.rebuildMenu()
                Self.showLauncher()
                if process.terminationStatus != 0 {
                    let detail = (try? String(contentsOf: logURL, encoding: .utf8))?
                        .split(separator: "\n")
                        .suffix(2)
                        .joined(separator: " ")
                    self?.error = detail?.isEmpty == false
                        ? detail!
                        : "The mirror session ended. Keep the iPhone unlocked, trusted, and on the same network, then reconnect."
                }
            }
        }
        do {
            try process.run()
            backend = process
            backendRunning = true
            daemonBridge?.sendSetMirrorActive(true)
            menuBarController.rebuildMenu()
            error = nil
            Self.hideLauncher()
            NSRunningApplication(processIdentifier: process.processIdentifier)?
                .activate(options: [.activateAllWindows, .activateIgnoringOtherApps])
        } catch {
            Self.showLauncher()
            self.error = "Couldn’t start the mirror session."
        }
    }

    func disconnect() {
        backend?.terminate()
    }

    private static func hideLauncher() {
        NSApp.setActivationPolicy(.accessory)
        NSApp.hide(nil)
    }

    private static func showLauncher() {
        NSApp.setActivationPolicy(.regular)
        NSApp.unhide(nil)
        NSApp.activate(ignoringOtherApps: true)
    }
}

// MARK: - Liquid Glass Primitives (macOS 12+ with Optical Directional Rim)

enum LiquidPalette {
    static let abyssInk = Color(red: 0x0E / 255.0, green: 0x10 / 255.0, blue: 0x16 / 255.0)
    static let deepSlate = Color(red: 0x14 / 255.0, green: 0x18 / 255.0, blue: 0x21 / 255.0)
    static let tideOrb = Color(red: 0x3E / 255.0, green: 0x6F / 255.0, blue: 0xA8 / 255.0).opacity(0.22)
    static let duskOrb = Color(red: 0x5B / 255.0, green: 0x4E / 255.0, blue: 0x7A / 255.0).opacity(0.14)
    static let chromeBody = Color(red: 0x1A / 255.0, green: 0x1E / 255.0, blue: 0x27 / 255.0).opacity(0.78)
    static let contactShadow = Color(red: 0x05 / 255.0, green: 0x07 / 255.0, blue: 0x0B / 255.0)

    static let frost = Color(red: 0xF4 / 255.0, green: 0xF6 / 255.0, blue: 0xFA / 255.0).opacity(0.96)
    static let mist = Color(red: 0xF4 / 255.0, green: 0xF6 / 255.0, blue: 0xFA / 255.0).opacity(0.64)
    static let haze = Color(red: 0xF4 / 255.0, green: 0xF6 / 255.0, blue: 0xFA / 255.0).opacity(0.40)

    static let tideBlue = Color(red: 0x74 / 255.0, green: 0xA9 / 255.0, blue: 0xE8 / 255.0)
    static let liveMint = Color(red: 0x6C / 255.0, green: 0xCB / 255.0, blue: 0x9A / 255.0)
    static let signalAmber = Color(red: 0xE8 / 255.0, green: 0xB6 / 255.0, blue: 0x6A / 255.0)
    static let emberRed = Color(red: 0xE0 / 255.0, green: 0x7A / 255.0, blue: 0x7A / 255.0)

    /// Dual-lobe specular rim stroke aligned to the global upper-left light (-0.55, -0.83)
    static func directionalRimGradient(
        primaryStrength: Double = 0.42,
        secondaryStrength: Double = 0.16
    ) -> AngularGradient {
        AngularGradient(
            gradient: Gradient(stops: [
                .init(color: frost.opacity(0.04), location: 0.00),
                .init(color: frost.opacity(secondaryStrength), location: 0.14),
                .init(color: frost.opacity(0.03), location: 0.30),
                .init(color: frost.opacity(0.03), location: 0.48),
                .init(color: frost.opacity(primaryStrength), location: 0.65),
                .init(color: frost.opacity(0.06), location: 0.84),
                .init(color: frost.opacity(0.04), location: 1.00),
            ]),
            center: .center
        )
    }
}

struct VisualEffectBlur: NSViewRepresentable {
    var material: NSVisualEffectView.Material
    var blendingMode: NSVisualEffectView.BlendingMode = .behindWindow
    var state: NSVisualEffectView.State = .active

    func makeNSView(context: Context) -> NSVisualEffectView {
        let view = NSVisualEffectView()
        view.material = material
        view.blendingMode = blendingMode
        view.state = state
        return view
    }

    func updateNSView(_ view: NSVisualEffectView, context: Context) {
        view.material = material
        view.blendingMode = blendingMode
        view.state = state
    }
}

struct WindowGlassConfigurator: NSViewRepresentable {
    var keepInMenuBar: Bool
    var explicitQuit: Bool

    final class Coordinator: NSObject, NSWindowDelegate {
        var keepInMenuBar: Bool
        var explicitQuit: Bool

        init(keepInMenuBar: Bool, explicitQuit: Bool) {
            self.keepInMenuBar = keepInMenuBar
            self.explicitQuit = explicitQuit
        }

        func windowShouldClose(_ sender: NSWindow) -> Bool {
            if keepInMenuBar && !explicitQuit {
                sender.orderOut(nil)
                NSApp.setActivationPolicy(.accessory)
                return false
            }
            return true
        }
    }

    func makeCoordinator() -> Coordinator {
        Coordinator(keepInMenuBar: keepInMenuBar, explicitQuit: explicitQuit)
    }

    func makeNSView(context: Context) -> NSView {
        let view = NSView()
        DispatchQueue.main.async {
            guard let window = view.window else { return }
            window.titlebarAppearsTransparent = true
            window.titleVisibility = .hidden
            window.styleMask.insert(.fullSizeContentView)
            window.isMovableByWindowBackground = false
            window.isOpaque = false
            window.backgroundColor = .clear
            window.delegate = context.coordinator
        }
        return view
    }

    func updateNSView(_ nsView: NSView, context: Context) {
        context.coordinator.keepInMenuBar = keepInMenuBar
        context.coordinator.explicitQuit = explicitQuit
    }
}

struct GlassSurface<Content: View>: View {
    var cornerRadius: CGFloat = 22
    var material: NSVisualEffectView.Material = .hudWindow
    var tintOpacity: Double = 0.08
    var accentTint: Color? = nil
    var showShadow: Bool = true
    @Environment(\.accessibilityReduceTransparency) private var reduceTransparency
    @AppStorage("glassQuality") private var glassQuality = "full"
    @ViewBuilder var content: () -> Content

    private var useChromeFallback: Bool {
        reduceTransparency || glassQuality == "off"
    }

    private var isLite: Bool {
        glassQuality == "lite"
    }

    var body: some View {
        ZStack {
            if useChromeFallback {
                RoundedRectangle(cornerRadius: cornerRadius, style: .continuous)
                    .fill(LiquidPalette.chromeBody)
            } else {
                VisualEffectBlur(material: material, blendingMode: .withinWindow)
                RoundedRectangle(cornerRadius: cornerRadius, style: .continuous)
                    .fill(
                        LinearGradient(
                            colors: [
                                (accentTint ?? Color.white).opacity(tintOpacity + 0.06),
                                LiquidPalette.abyssInk.opacity(0.18),
                                Color.white.opacity(tintOpacity * 0.25),
                            ],
                            startPoint: .topLeading,
                            endPoint: .bottomTrailing
                        )
                    )
            }
            content()
        }
        .clipShape(RoundedRectangle(cornerRadius: cornerRadius, style: .continuous))
        .overlay(
            RoundedRectangle(cornerRadius: cornerRadius, style: .continuous)
                .strokeBorder(
                    LiquidPalette.directionalRimGradient(
                        primaryStrength: useChromeFallback ? 0.18 : (isLite ? 0.28 : 0.44),
                        secondaryStrength: useChromeFallback ? 0.06 : 0.16
                    ),
                    lineWidth: 1
                )
        )
        .shadow(
            color: (showShadow && !isLite && !useChromeFallback)
                ? LiquidPalette.contactShadow.opacity(0.32)
                : .clear,
            radius: 18,
            x: 0,
            y: 8
        )
    }
}

struct AmbientGlassBackdrop: View {
    var accent: Color
    @Environment(\.accessibilityReduceTransparency) private var reduceTransparency
    @AppStorage("glassQuality") private var glassQuality = "full"

    var body: some View {
        ZStack {
            if !(reduceTransparency || glassQuality == "off") {
                VisualEffectBlur(material: .underWindowBackground, blendingMode: .behindWindow)
            }
            LinearGradient(
                colors: [
                    LiquidPalette.abyssInk.opacity(0.94),
                    LiquidPalette.deepSlate.opacity(0.92),
                ],
                startPoint: .topLeading,
                endPoint: .bottomTrailing
            )
            RadialGradient(
                colors: [LiquidPalette.tideOrb, .clear],
                center: UnitPoint(x: 0.22, y: 0.20),
                startRadius: 20,
                endRadius: 360
            )
            RadialGradient(
                colors: [LiquidPalette.duskOrb, .clear],
                center: UnitPoint(x: 0.80, y: 0.82),
                startRadius: 20,
                endRadius: 320
            )
        }
        .ignoresSafeArea()
    }
}

struct DeviceRow: View {
    let device: Device
    let selected: Bool

    var body: some View {
        HStack(spacing: 12) {
            ZStack {
                Circle()
                    .fill(selected ? LiquidPalette.tideBlue.opacity(0.24) : Color.white.opacity(0.06))
                    .frame(width: 32, height: 32)
                Image(systemName: device.connection_type == .usb ? "cable.connector" : "wifi")
                    .font(.system(size: 13.5, weight: .semibold))
                    .foregroundColor(selected ? LiquidPalette.tideBlue : LiquidPalette.mist)
            }
            VStack(alignment: .leading, spacing: 2) {
                Text(device.displayName)
                    .font(.system(size: 13, weight: .semibold))
                    .foregroundColor(LiquidPalette.frost)
                    .lineLimit(1)
                HStack(spacing: 6) {
                    Text(device.connection_type.label)
                        .font(.system(size: 11))
                        .foregroundColor(LiquidPalette.mist)
                    Text(device.isAndroid ? "H.264" : "HEVC")
                        .font(.system(size: 9.5, weight: .medium, design: .monospaced))
                        .foregroundColor(selected ? LiquidPalette.tideBlue : LiquidPalette.haze)
                }
            }
            Spacer()
            Circle()
                .fill(selected ? LiquidPalette.liveMint : LiquidPalette.liveMint.opacity(0.85))
                .frame(width: 7, height: 7)
                .shadow(color: LiquidPalette.liveMint.opacity(selected ? 0.55 : 0.25), radius: 4)
        }
        .padding(.horizontal, 12)
        .frame(height: 54)
        .background {
            if selected {
                RoundedRectangle(cornerRadius: 13, style: .continuous)
                    .fill(
                        LinearGradient(
                            colors: [
                                LiquidPalette.tideBlue.opacity(0.28),
                                LiquidPalette.tideBlue.opacity(0.14),
                            ],
                            startPoint: .topLeading,
                            endPoint: .bottomTrailing
                        )
                    )
                    .overlay(
                        RoundedRectangle(cornerRadius: 13, style: .continuous)
                            .strokeBorder(LiquidPalette.directionalRimGradient(primaryStrength: 0.45, secondaryStrength: 0.16), lineWidth: 1)
                    )
            } else {
                Color.clear
            }
        }
        .overlay(alignment: .leading) {
            // Accent rail marks the active mirror target at a glance.
            if selected {
                Capsule()
                    .fill(LiquidPalette.tideBlue)
                    .frame(width: 3, height: 28)
                    .padding(.leading, 5)
            }
        }
        .contentShape(Rectangle())
    }
}

struct GlassModeSelector: View {
    @Binding var selection: String
    var onSelect: () -> Void
    @Namespace private var thumbNamespace

    var body: some View {
        HStack(spacing: 4) {
            ForEach(TransportMode.allCases) { mode in
                let isSelected = selection == mode.rawValue
                Button {
                    withAnimation(.spring(response: 0.32, dampingFraction: 0.78)) {
                        selection = mode.rawValue
                    }
                    onSelect()
                } label: {
                    VStack(spacing: 3) {
                        Image(systemName: mode.icon)
                            .font(.system(size: 11, weight: .semibold))
                        Text(mode.title)
                            .font(.system(size: 10.5, weight: isSelected ? .semibold : .medium))
                    }
                    .foregroundColor(isSelected ? LiquidPalette.frost : LiquidPalette.mist)
                    .frame(maxWidth: .infinity)
                    .padding(.vertical, 7)
                    .background {
                        if isSelected {
                            RoundedRectangle(cornerRadius: 9, style: .continuous)
                                .fill(
                                    LinearGradient(
                                        colors: [
                                            Color.white.opacity(0.22),
                                            LiquidPalette.tideBlue.opacity(0.14),
                                        ],
                                        startPoint: .topLeading,
                                        endPoint: .bottomTrailing
                                    )
                                )
                                .overlay(
                                    RoundedRectangle(cornerRadius: 9, style: .continuous)
                                        .strokeBorder(
                                            LiquidPalette.directionalRimGradient(primaryStrength: 0.46, secondaryStrength: 0.16),
                                            lineWidth: 1
                                        )
                                )
                                .matchedGeometryEffect(id: "modeThumb", in: thumbNamespace)
                        }
                    }
                    .contentShape(Rectangle())
                }
                .contentShape(Rectangle())
                .buttonStyle(.plain)
            }
        }
        .padding(4)
        .background(
            RoundedRectangle(cornerRadius: 12, style: .continuous)
                .fill(LiquidPalette.abyssInk.opacity(0.56))
        )
        .overlay(
            RoundedRectangle(cornerRadius: 12, style: .continuous)
                .strokeBorder(LiquidPalette.directionalRimGradient(primaryStrength: 0.18, secondaryStrength: 0.06), lineWidth: 1)
        )
    }
}

struct ContentView: View {
    @EnvironmentObject private var model: LauncherModel

    private var stageAccent: Color {
        LiquidPalette.tideBlue
    }

    var body: some View {
        ZStack {
            AmbientGlassBackdrop(accent: stageAccent)
            WindowGlassConfigurator(
                keepInMenuBar: model.keepInMenuBar,
                explicitQuit: model.explicitQuit
            )

            HStack(spacing: 16) {
                sidebarCard
                    .frame(width: 268)

                if model.showNotificationsPanel {
                    NotificationsStageView()
                        .frame(maxWidth: .infinity, maxHeight: .infinity)
                } else {
                    stageCard
                        .frame(maxWidth: .infinity, maxHeight: .infinity)
                }
            }
            .padding(.top, 34)
            .padding([.horizontal, .bottom], 18)
        }
        .preferredColorScheme(.dark)
        .frame(minWidth: 780, idealWidth: 860, minHeight: 520, idealHeight: 560)
        .task { model.start() }
    }

    private var sidebarCard: some View {
        GlassSurface(cornerRadius: 22, material: .hudWindow, tintOpacity: 0.06) {
            VStack(alignment: .leading, spacing: 14) {
                HStack(spacing: 8) {
                    Image(systemName: "iphone.gen3")
                        .font(.system(size: 14, weight: .semibold))
                        .foregroundColor(LiquidPalette.frost)
                    Text("iPhone Mirror")
                        .font(.system(size: 15, weight: .bold))
                        .foregroundColor(LiquidPalette.frost)
                    Spacer()
                    Button {
                        withAnimation(.easeInOut(duration: 0.16)) {
                            model.showNotificationsPanel.toggle()
                            if model.showNotificationsPanel {
                                model.unreadNotificationCount = 0
                            }
                        }
                    } label: {
                        ZStack(alignment: .topTrailing) {
                            Image(systemName: model.bleAncsState.isHealthy ? "bell.badge.fill" : "bell")
                                .font(.system(size: 12, weight: .semibold))
                                .foregroundColor(model.showNotificationsPanel ? LiquidPalette.frost : LiquidPalette.mist)
                                .padding(6)
                                .background(
                                    (model.showNotificationsPanel
                                        ? LiquidPalette.tideBlue.opacity(0.45)
                                        : Color.white.opacity(0.08)),
                                    in: Circle()
                                )
                            if model.unreadNotificationCount > 0 && !model.showNotificationsPanel {
                                Circle()
                                    .fill(LiquidPalette.tideBlue)
                                    .frame(width: 7, height: 7)
                                    .offset(x: -1, y: 1)
                            }
                        }
                    }
                    .buttonStyle(.plain)
                    .help("iPhone Notifications")
                    Button { Task { await model.scan(manual: true) } } label: {
                        Image(systemName: "arrow.clockwise")
                            .font(.system(size: 12, weight: .semibold))
                            .foregroundColor(model.isManualScanning ? LiquidPalette.frost : LiquidPalette.mist)
                            .rotationEffect(.degrees(model.isManualScanning ? 360 : 0))
                            .animation(
                                model.isManualScanning
                                    ? .linear(duration: 0.7).repeatForever(autoreverses: false)
                                    : .easeOut(duration: 0.2),
                                value: model.isManualScanning
                            )
                            .padding(6)
                            .background(
                                (model.isManualScanning
                                    ? LiquidPalette.tideBlue.opacity(0.45)
                                    : Color.white.opacity(0.08)),
                                in: Circle()
                            )
                    }
                    .buttonStyle(.plain)
                    .disabled(model.isManualScanning)
                    .keyboardShortcut("r", modifiers: .command)
                    .help("Scan again")
                }

                GlassModeSelector(selection: $model.transport) {
                    model.selectedID = model.filteredDevices.first?.id
                }

                if model.transport == "airplay" {
                    HStack(spacing: 8) {
                        Image(systemName: "airplayvideo")
                            .foregroundColor(LiquidPalette.tideBlue)
                        VStack(alignment: .leading, spacing: 2) {
                            Text("AirPlay Receiver Mode")
                                .font(.system(size: 12, weight: .semibold))
                                .foregroundColor(LiquidPalette.frost)
                            Text(model.selected != nil
                                ? "Hybrid HID ready via \(model.selected!.displayName)"
                                : "Standard H.264 wireless receiver")
                                .font(.system(size: 10.5))
                                .foregroundColor(LiquidPalette.mist)
                                .lineLimit(2)
                        }
                    }
                    .padding(10)
                    .frame(maxWidth: .infinity, alignment: .leading)
                    .background(LiquidPalette.tideBlue.opacity(0.10), in: RoundedRectangle(cornerRadius: 12, style: .continuous))
                    .overlay(
                        RoundedRectangle(cornerRadius: 12, style: .continuous)
                            .strokeBorder(LiquidPalette.directionalRimGradient(primaryStrength: 0.24, secondaryStrength: 0.08), lineWidth: 1)
                    )
                }

                if model.filteredDevices.isEmpty {
                    VStack(alignment: .leading, spacing: 8) {
                        Image(systemName: model.transport == "airplay" ? "antenna.radiowaves.left.and.right" : "iphone.slash")
                            .font(.system(size: 22, weight: .light))
                            .foregroundColor(LiquidPalette.mist)
                        Text(model.transport == "airplay" ? "No wired/paired iPhone required" : "No phone found")
                            .font(.system(size: 13, weight: .semibold))
                            .foregroundColor(LiquidPalette.frost)
                        Text(
                            model.transport == "airplay"
                                ? "Start the receiver directly, then pick “iPhone Mirror” in iPhone Control Center."
                                : (model.transport == "wifi"
                                    ? "Connect once via cable and trust this Mac to mirror over Wi-Fi."
                                    : "Connect via USB, or pair once for Wi-Fi mirroring.")
                        )
                        .font(.system(size: 11.5))
                        .foregroundColor(LiquidPalette.mist)
                        .fixedSize(horizontal: false, vertical: true)
                    }
                    .padding(.top, 6)
                } else {
                    VStack(alignment: .leading, spacing: 8) {
                        // Section header groups the device list and shows the live count.
                        HStack {
                            Text("DEVICES")
                                .font(.system(size: 9.5, weight: .bold))
                                .foregroundColor(LiquidPalette.haze)
                            Spacer()
                            Text("\(model.filteredDevices.count)")
                                .font(.system(size: 9.5, weight: .bold))
                                .foregroundColor(LiquidPalette.mist)
                                .padding(.horizontal, 7)
                                .padding(.vertical, 2)
                                .background(Color.white.opacity(0.07), in: Capsule())
                        }
                        .padding(.horizontal, 2)

                        ScrollView {
                            LazyVStack(spacing: 2) {
                                ForEach(Array(model.filteredDevices.enumerated()), id: \.element.id) { index, device in
                                    let isSel = model.selected?.id == device.id
                                    VStack(spacing: 0) {
                                        DeviceRow(device: device, selected: isSel)
                                            .onTapGesture { model.selectedID = device.id }
                                        if !isSel && index + 1 < model.filteredDevices.count {
                                            Rectangle()
                                                .fill(Color.white.opacity(0.08))
                                                .frame(height: 1)
                                                .padding(.horizontal, 12)
                                        }
                                    }
                                }
                            }
                        }
                    }
                }

                if model.filteredDevices.isEmpty, model.transport != "usb", !model.uniqueNearbyDevices.isEmpty {
                    VStack(alignment: .leading, spacing: 6) {
                        Text("Discovered on Wi-Fi")
                            .font(.system(size: 11, weight: .semibold))
                            .foregroundColor(LiquidPalette.haze)
                        ForEach(model.uniqueNearbyDevices.prefix(3)) { device in
                            HStack(spacing: 8) {
                                Image(systemName: "wifi")
                                    .font(.system(size: 11))
                                    .foregroundColor(LiquidPalette.tideBlue)
                                VStack(alignment: .leading, spacing: 1) {
                                    Text(device.displayName)
                                        .font(.system(size: 11.5, weight: .medium))
                                        .foregroundColor(LiquidPalette.frost)
                                        .lineLimit(1)
                                    Text("Bonjour active")
                                        .font(.system(size: 9.5))
                                        .foregroundColor(LiquidPalette.haze)
                                }
                            }
                            .padding(.vertical, 2)
                        }
                    }
                }

                Spacer()

                HStack {
                    VStack(alignment: .leading, spacing: 3) {
                        HStack(spacing: 6) {
                            if model.isManualScanning {
                                ProgressView()
                                    .controlSize(.small)
                                    .scaleEffect(0.58)
                                    .frame(width: 10, height: 10)
                                Text("Scanning…")
                            } else {
                                Circle()
                                    .fill(model.error == nil ? LiquidPalette.liveMint : LiquidPalette.signalAmber)
                                    .frame(width: 6, height: 6)
                                Text(model.transport == "airplay" ? "AirPlay ready" : "Discovery active")
                            }
                        }
                        Text(AppInfo.label)
                            .font(.system(size: 10, design: .monospaced))
                            .foregroundColor(LiquidPalette.haze)
                    }
                    .font(.system(size: 10.5))
                    .foregroundColor(LiquidPalette.mist)
                    Spacer()
                    Button {
                        if model.availableUpdate != nil {
                            Task { await model.installAvailableUpdate() }
                        } else {
                            Task { await model.checkForUpdates(silent: false) }
                        }
                    } label: {
                        HStack(spacing: 4) {
                            Image(systemName: model.availableUpdate != nil ? "arrow.down.circle.fill" : "arrow.triangle.2.circlepath")
                                .font(.system(size: 10.5, weight: .semibold))
                            if model.isInstallingUpdate {
                                Text("Updating…")
                                    .font(.system(size: 10, weight: .semibold))
                            } else if let update = model.availableUpdate {
                                Text("v\(update.version)")
                                    .font(.system(size: 10, weight: .semibold, design: .monospaced))
                            }
                        }
                        .foregroundColor(model.availableUpdate != nil ? LiquidPalette.frost : LiquidPalette.mist)
                        .padding(.horizontal, 8)
                        .padding(.vertical, 5)
                        .background(
                            (model.availableUpdate != nil
                                ? LiquidPalette.tideBlue.opacity(0.45)
                                : Color.white.opacity(0.08)),
                            in: Capsule()
                        )
                        .overlay(
                            Capsule()
                                .strokeBorder(LiquidPalette.directionalRimGradient(primaryStrength: 0.30, secondaryStrength: 0.10), lineWidth: 1)
                        )
                    }
                    .buttonStyle(.plain)
                    .disabled(model.isCheckingUpdates || model.isInstallingUpdate)
                    .help(model.availableUpdate != nil ? "Install update" : "Check for GitHub updates")
                }
            }
            .padding(18)
        }
    }

    private var stageCard: some View {
        GlassSurface(cornerRadius: 22, material: .hudWindow, tintOpacity: 0.05) {
            VStack(spacing: 0) {
                if let update = model.availableUpdate, !model.updateDismissed {
                    updateBanner(update)
                }

                Spacer()

                if model.transport == "airplay" {
                    ZStack {
                        Circle()
                            .fill(
                                RadialGradient(
                                    colors: [LiquidPalette.tideOrb, .clear],
                                    center: .center,
                                    startRadius: 8,
                                    endRadius: 72
                                )
                            )
                            .frame(width: 140, height: 140)
                        Image(systemName: "airplayvideo")
                            .font(.system(size: 62, weight: .light))
                            .foregroundColor(LiquidPalette.frost)
                    }
                    .padding(.bottom, 12)

                    Text("AirPlay H.264 Receiver")
                        .font(.system(size: 25, weight: .bold))
                        .foregroundColor(LiquidPalette.frost)

                    Text("Open Control Center → Screen Mirroring on your iPhone and select “iPhone Mirror”.")
                        .font(.system(size: 13))
                        .foregroundColor(LiquidPalette.mist)
                        .multilineTextAlignment(.center)
                        .frame(maxWidth: 380)
                        .padding(.top, 8)

                    HStack(spacing: 8) {
                        Image(systemName: model.selected != nil ? "hand.tap.fill" : "eye")
                            .font(.system(size: 11))
                        Text(
                            model.selected != nil
                                ? "Hybrid touch & keyboard enabled via \(model.selected!.connection_type.label)"
                                : "Video + Audio mode (connect USB/Wi-Fi once to add touch control)"
                        )
                        .font(.system(size: 11.5, weight: .medium))
                    }
                    .foregroundColor(LiquidPalette.frost)
                    .padding(.horizontal, 14)
                    .padding(.vertical, 7)
                    .background(Color.white.opacity(0.08), in: Capsule())
                    .overlay(
                        Capsule()
                            .strokeBorder(LiquidPalette.directionalRimGradient(primaryStrength: 0.34, secondaryStrength: 0.12), lineWidth: 1)
                    )
                    .padding(.top, 16)

                    glassPrimaryButton(
                        title: model.backendRunning ? "Stop Receiver" : "Start AirPlay Receiver"
                    ) {
                        model.backendRunning ? model.disconnect() : model.connect()
                    }
                    .padding(.top, 24)
                } else if let device = model.selected {
                    ZStack {
                        Circle()
                            .fill(
                                RadialGradient(
                                    colors: [LiquidPalette.tideOrb, .clear],
                                    center: .center,
                                    startRadius: 8,
                                    endRadius: 74
                                )
                            )
                            .frame(width: 144, height: 144)
                        RoundedRectangle(cornerRadius: 14, style: .continuous)
                            .strokeBorder(LiquidPalette.directionalRimGradient(primaryStrength: 0.45, secondaryStrength: 0.18), lineWidth: 1)
                            .frame(width: 48, height: 78)
                        Image(systemName: device.connection_type == .usb ? "iphone.gen3" : "iphone.radiowaves.left.and.right")
                            .font(.system(size: 62, weight: .ultraLight))
                            .foregroundColor(LiquidPalette.frost)
                    }
                    .padding(.bottom, 14)

                    Text("Ready to mirror")
                        .font(.system(size: 25, weight: .bold))
                        .foregroundColor(LiquidPalette.frost)

                    HStack(spacing: 6) {
                        Text("\(device.displayName) · \(device.connection_type.label)")
                            .font(.system(size: 13))
                            .foregroundColor(LiquidPalette.mist)
                        Text(device.isAndroid ? "H.264" : "HEVC")
                            .font(.system(size: 10.5, weight: .medium, design: .monospaced))
                            .foregroundColor(LiquidPalette.tideBlue)
                            .padding(.horizontal, 7)
                            .padding(.vertical, 2)
                            .background(LiquidPalette.tideBlue.opacity(0.16), in: Capsule())
                    }
                    .padding(.top, 6)

                    glassPrimaryButton(
                        title: model.backendRunning ? "Disconnect" : "Start Mirroring"
                    ) {
                        model.backendRunning ? model.disconnect() : model.connect()
                    }
                    .padding(.top, 26)

                    if !model.backendRunning, (model.usbDevice != nil || model.transport == "wifi") {
                        glassPairButton
                            .padding(.top, 10)
                    }
                } else {
                    ZStack {
                        Circle()
                            .fill(
                                RadialGradient(
                                    colors: [LiquidPalette.duskOrb, .clear],
                                    center: .center,
                                    startRadius: 6,
                                    endRadius: 68
                                )
                            )
                            .frame(width: 130, height: 130)
                        RoundedRectangle(cornerRadius: 11, style: .continuous)
                            .strokeBorder(LiquidPalette.directionalRimGradient(primaryStrength: 0.28, secondaryStrength: 0.10), lineWidth: 1)
                            .frame(width: 40, height: 66)
                            .offset(x: 12, y: 4)
                        RoundedRectangle(cornerRadius: 12, style: .continuous)
                            .strokeBorder(LiquidPalette.directionalRimGradient(primaryStrength: 0.44, secondaryStrength: 0.16), lineWidth: 1)
                            .frame(width: 42, height: 70)
                            .offset(x: -10, y: -4)
                    }
                    .padding(.bottom, 14)

                    Text("Connect a Phone")
                        .font(.system(size: 24, weight: .bold))
                        .foregroundColor(LiquidPalette.frost)

                    Text("Connect via USB, or pair once for Wi-Fi mirroring. Also supports Android USB Debugging & AirPlay.")
                        .font(.system(size: 13))
                        .foregroundColor(LiquidPalette.mist)
                        .multilineTextAlignment(.center)
                        .frame(maxWidth: 390)
                        .padding(.top, 8)

                    if model.usbDevice != nil || model.transport == "wifi" {
                        glassPairButton
                            .padding(.top, 18)
                    }
                }

                if let status = model.pairingStatus {
                    HStack(spacing: 8) {
                        Image(systemName: model.isPairing ? "arrow.triangle.2.circlepath" : "checkmark.circle.fill")
                            .font(.system(size: 12, weight: .semibold))
                            .foregroundColor(LiquidPalette.liveMint)
                        Text(status)
                            .font(.system(size: 12))
                            .foregroundColor(LiquidPalette.frost)
                    }
                    .multilineTextAlignment(.center)
                    .padding(.horizontal, 14)
                    .padding(.vertical, 8)
                    .background(LiquidPalette.liveMint.opacity(0.16), in: RoundedRectangle(cornerRadius: 12, style: .continuous))
                    .overlay(
                        RoundedRectangle(cornerRadius: 12, style: .continuous)
                            .strokeBorder(LiquidPalette.directionalRimGradient(primaryStrength: 0.34, secondaryStrength: 0.10), lineWidth: 1)
                    )
                    .padding(.top, 16)
                }

                if let error = model.error {
                    Text(error)
                        .font(.system(size: 12))
                        .foregroundColor(LiquidPalette.frost)
                        .multilineTextAlignment(.center)
                        .frame(maxWidth: 400)
                        .padding(.horizontal, 14)
                        .padding(.vertical, 8)
                        .background(LiquidPalette.emberRed.opacity(0.24), in: RoundedRectangle(cornerRadius: 12, style: .continuous))
                        .overlay(
                            RoundedRectangle(cornerRadius: 12, style: .continuous)
                                .strokeBorder(LiquidPalette.directionalRimGradient(primaryStrength: 0.36, secondaryStrength: 0.12), lineWidth: 1)
                        )
                        .padding(.top, 20)
                }

                Spacer()
            }
            .padding(34)
        }
    }

    private func updateBanner(_ update: AvailableUpdate) -> some View {
        HStack(spacing: 10) {
            Image(systemName: "sparkles")
                .font(.system(size: 12, weight: .semibold))
                .foregroundColor(LiquidPalette.tideBlue)
            Text(
                model.isInstallingUpdate
                    ? (model.updateStatusMessage ?? "Updating to v\(update.version)…")
                    : model.updateFailed
                        ? "Auto-update v\(update.version) failed"
                        : "Update available: v\(update.version)"
            )
            .font(.system(size: 12, weight: .semibold))
            .foregroundColor(LiquidPalette.frost)
            .lineLimit(1)
            Spacer()
            if model.isInstallingUpdate {
                ProgressView()
                    .controlSize(.small)
                    .scaleEffect(0.7)
                Text("Updating…")
                    .font(.system(size: 11.5, weight: .semibold))
                    .foregroundColor(LiquidPalette.mist)
            } else {
                if model.updateFailed {
                    Button("Open Page") {
                        model.openUpdateDownload()
                    }
                    .buttonStyle(.plain)
                    .font(.system(size: 11, weight: .semibold))
                    .foregroundColor(LiquidPalette.frost)
                    .padding(.horizontal, 9)
                    .padding(.vertical, 4)
                    .background(Color.white.opacity(0.14), in: Capsule())
                }
                Button(model.updateFailed ? "Retry" : "Update") {
                    Task { await model.installAvailableUpdate() }
                }
                .buttonStyle(.plain)
                .font(.system(size: 11.5, weight: .semibold))
                .foregroundColor(LiquidPalette.frost)
                .padding(.horizontal, 10)
                .padding(.vertical, 4)
                .background(LiquidPalette.tideBlue.opacity(0.72), in: Capsule())
                Button {
                    model.updateDismissed = true
                } label: {
                    Image(systemName: "xmark")
                        .font(.system(size: 10, weight: .bold))
                        .foregroundColor(LiquidPalette.mist)
                        .padding(4)
                }
                .buttonStyle(.plain)
            }
        }
        .padding(.horizontal, 14)
        .padding(.vertical, 9)
        .background(Color.white.opacity(0.08), in: RoundedRectangle(cornerRadius: 14, style: .continuous))
        .overlay(
            RoundedRectangle(cornerRadius: 14, style: .continuous)
                .strokeBorder(LiquidPalette.directionalRimGradient(primaryStrength: 0.34, secondaryStrength: 0.12), lineWidth: 1)
        )
        .padding(.bottom, 12)
    }

    private var glassPairButton: some View {
        Button {
            Task { await model.pairWifi() }
        } label: {
            HStack(spacing: 7) {
                if model.isPairing {
                    ProgressView()
                        .controlSize(.small)
                        .scaleEffect(0.7)
                } else {
                    Image(systemName: "link.badge.plus")
                        .font(.system(size: 11.5, weight: .semibold))
                }
                Text(model.isPairing ? "Pairing Wi-Fi…" : "Pair Wi-Fi via USB")
                    .font(.system(size: 12.5, weight: .medium))
            }
            .foregroundColor(model.usbDevice != nil ? LiquidPalette.frost : LiquidPalette.haze)
            .padding(.horizontal, 16)
            .padding(.vertical, 8)
            .background(Color.white.opacity(0.08), in: Capsule())
            .overlay(
                Capsule()
                    .strokeBorder(LiquidPalette.directionalRimGradient(primaryStrength: 0.32, secondaryStrength: 0.12), lineWidth: 1)
            )
        }
        .buttonStyle(.plain)
        .disabled(model.isPairing || model.usbDevice == nil)
        .help(
            model.usbDevice != nil
                ? "Pair the USB iPhone for wireless Wi-Fi mirroring"
                : "Connect your iPhone via USB cable to pair Wi-Fi"
        )
    }

    private func glassPrimaryButton(title: String, action: @escaping () -> Void) -> some View {
        let tint = model.backendRunning ? LiquidPalette.emberRed : LiquidPalette.tideBlue
        return Button(action: action) {
            HStack(spacing: 8) {
                Image(systemName: model.backendRunning ? "stop.fill" : "play.fill")
                    .font(.system(size: 12, weight: .bold))
                Text(title)
                    .font(.system(size: 14, weight: .semibold))
            }
            .foregroundColor(LiquidPalette.frost)
            .padding(.horizontal, 26)
            .frame(minHeight: 44)
            .background(
                LinearGradient(
                    colors: [tint.opacity(0.84), tint.opacity(0.62)],
                    startPoint: .topLeading,
                    endPoint: .bottomTrailing
                ),
                in: Capsule()
            )
            .overlay(
                Capsule()
                    .strokeBorder(LiquidPalette.directionalRimGradient(primaryStrength: 0.56, secondaryStrength: 0.22), lineWidth: 1.2)
            )
            .shadow(color: LiquidPalette.contactShadow.opacity(0.38), radius: 14, x: 0, y: 6)
        }
        .buttonStyle(.plain)
        .keyboardShortcut(.defaultAction)
    }
}

struct GroupedFormStyle: ViewModifier {
    func body(content: Content) -> some View {
        if #available(macOS 13.0, *) {
            content.formStyle(.grouped)
        } else {
            content.padding(12)
        }
    }
}

struct SettingsView: View {
    @EnvironmentObject private var model: LauncherModel
    @AppStorage("transport") private var transport = "auto"
    @AppStorage("autoRotate") private var autoRotate = true
    @AppStorage("autoConnect") private var autoConnect = false
    @AppStorage("autoCheckUpdates") private var autoCheckUpdates = true
    @AppStorage("streamBitrate") private var streamBitrate = "auto"
    @AppStorage("airplayResolution") private var airplayResolution = "1080p"
    @AppStorage("airplayFps") private var airplayFps = 60
    @AppStorage("showMirrorToolbar") private var showMirrorToolbar = true
    @AppStorage("glassQuality") private var glassQuality = "full"

    var body: some View {
        Form {
            Picker("Connection", selection: $transport) {
                Text("Automatic").tag("auto")
                Text("USB only").tag("usb")
                Text("Wi-Fi only").tag("wifi")
                Text("AirPlay (H.264)").tag("airplay")
            }

            Section("Video & Quality") {
                Picker("Bitrate (USB / Wi-Fi)", selection: $streamBitrate) {
                    Text("Auto (Max)").tag("auto")
                    Text("High (25 Mbps)").tag("high")
                    Text("Balanced (12 Mbps)").tag("balanced")
                    Text("Wi-Fi Saver (6 Mbps)").tag("saver")
                }
                Picker("AirPlay Resolution", selection: $airplayResolution) {
                    Text("720p HD").tag("720p")
                    Text("1080p Full HD").tag("1080p")
                    Text("1440p QHD").tag("1440p")
                    Text("4K UHD").tag("4k")
                }
                Picker("AirPlay Frame Rate", selection: $airplayFps) {
                    Text("60 fps").tag(60)
                    Text("30 fps").tag(30)
                }
            }
            Section("Liquid Glass & Mirror Overlay") {
                Toggle("Show mirror toolbar overlay", isOn: $showMirrorToolbar)
                Picker("Glass quality", selection: $glassQuality) {
                    Text("Full").tag("full")
                    Text("Lite").tag("lite")
                    Text("Off (Opaque Chrome)").tag("off")
                }
            }
            Toggle("Connect automatically when an iPhone appears", isOn: $autoConnect)
            Toggle("Resize the mirror window when orientation changes", isOn: $autoRotate)
            Toggle("Check for updates on launch", isOn: $autoCheckUpdates)

            Section("iPhone Notifications") {
                Toggle("Enable iPhone notifications", isOn: $model.notificationsEnabled)
                    .onChange(of: model.notificationsEnabled) { _ in
                        model.handleNotificationsEnabledChanged()
                    }
                Toggle("Keep running in Menu Bar when closed", isOn: $model.keepInMenuBar)
                    .onChange(of: model.keepInMenuBar) { _ in model.syncNotificationSettings() }
                Toggle("Mute banners while mirroring", isOn: $model.muteWhileMirroring)
                    .onChange(of: model.muteWhileMirroring) { _ in model.syncNotificationSettings() }
                Toggle("Hide message previews (Privacy)", isOn: $model.hideNotificationPreviews)
                    .onChange(of: model.hideNotificationPreviews) { _ in model.syncNotificationSettings() }
                Toggle("Enable Local HTTP Relay fallback", isOn: $model.relayEnabled)
                    .onChange(of: model.relayEnabled) { _ in model.syncNotificationSettings() }
                HStack {
                    Text(model.bleAncsState.statusText)
                        .font(.system(size: 11))
                        .foregroundStyle(.secondary)
                    Spacer()
                    Button("Send Test") {
                        model.sendTestNotification()
                    }
                }
            }

            HStack(spacing: 10) {
                Button(model.isCheckingUpdates ? "Checking…" : "Check for Updates") {
                    Task { await model.checkForUpdates(silent: false) }
                }
                .disabled(model.isCheckingUpdates || model.isInstallingUpdate)

                if model.availableUpdate != nil {
                    Button(model.isInstallingUpdate ? "Updating…" : "Install Update") {
                        Task { await model.installAvailableUpdate() }
                    }
                    .disabled(model.isInstallingUpdate)

                    if model.updateFailed {
                        Button("Open Page") {
                            model.openUpdateDownload()
                        }
                    }
                }
                Spacer()
                if let msg = model.updateStatusMessage {
                    Text(msg)
                        .font(.system(size: 11))
                        .foregroundStyle(.secondary)
                        .lineLimit(1)
                }
            }

            HStack {
                Spacer()
                Text(AppInfo.label)
                    .font(.system(size: 11))
                    .foregroundStyle(.tertiary)
                Spacer()
            }
        }
        .modifier(GroupedFormStyle())
        .padding(8)
        .frame(width: 500, height: 610)
    }
}

@main
struct IPhoneMirrorLauncher: App {
    @StateObject private var model = LauncherModel()

    var body: some Scene {
        WindowGroup("iPhone Mirror") {
            ContentView().environmentObject(model)
        }
        .commands {
            CommandGroup(replacing: .appTermination) {
                Button("Quit iPhone Mirror") {
                    model.prepareForExplicitQuit()
                    NSApp.terminate(nil)
                }
                .keyboardShortcut("q", modifiers: .command)
            }
        }

        Settings { SettingsView().environmentObject(model) }
    }
}
