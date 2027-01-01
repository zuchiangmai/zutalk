import AppKit
import Carbon

private struct Snapshot: Decodable {
    let shown, venueLive: Bool
    let venue: String
    let language, status: String?
    let scenes: CaptionScenes
    let session, seq: UInt64
    let frame: CaptionFrame
}

private struct Request: Decodable {
    let op: String
    let screen: UInt32?
    let scene: String?
    let languages: [String]?
    let audience: Bool?

    var selection: [String]? {
        guard let languages, languages.count <= 4, Set(languages).count == languages.count,
              languages.allSatisfy({ !$0.isEmpty && $0.utf8.count <= 64 }) else { return nil }
        return languages
    }
}

public typealias Host = @convention(c) (UnsafePointer<UInt8>, Int) -> Void

@MainActor
private final class CaptionController: NSObject, NSMenuDelegate {
    private let host: Host
    private let dictionaries: [String: [String: String]]
    private var state: CaptionState?
    private var suspended = false
    private var findWhenShown = false
    private var status: NSStatusItem?
    private var presentationActivity: NSObjectProtocol?
    private var shortcut: EventHotKeyRef?
    private var handler: EventHandlerRef?
    private lazy var panels = CaptionPanels { [weak self] in self?.handle($0) }

    init(words: [String: [String: String]], host: @escaping Host) {
        self.dictionaries = words
        self.host = host
        super.init()
        NotificationCenter.default.addObserver(self, selector: #selector(report),
            name: NSApplication.didChangeScreenParametersNotification, object: nil)
    }

    private var displays: [[String: Any]] {
        NSScreen.screens.compactMap { screen in
            guard let id = screen.deviceDescription[NSDeviceDescriptionKey("NSScreenNumber")] as? NSNumber
            else { return nil }
            return ["id": id, "name": screen.localizedName]
        }
    }

    private func send(_ op: String, _ fields: [String: Any] = [:]) {
        var payload = fields
        payload["op"] = op
        guard let data = try? JSONSerialization.data(withJSONObject: payload) else { return }
        data.withUnsafeBytes { raw in
            if let bytes = raw.bindMemory(to: UInt8.self).baseAddress { host(bytes, raw.count) }
        }
    }

    @objc private func report() {
        var payload: [String: Any] = [
            "screens": displays, "suspended": suspended,
            "personalLanguages": state?.personalLanguages ?? [],
            "audienceLanguages": state?.audienceLanguages ?? [],
            "audience": NSNull(),
        ]
        if let audience = state?.audience {
            payload["audience"] = ["screen": audience.screen, "scene": audience.scene]
        }
        send("outputs", payload)
    }

    private func handle(_ action: CaptionAction) {
        switch action {
        case .drawn(let scene, let seq):
            send("drawn", ["scene": scene, "seq": seq])
        case .geometry(let rect):
            send("geometry", ["rect": ["x": rect.x, "y": rect.y, "width": rect.width, "height": rect.height]])
        case .lock: send("lock")
        case .settings: send("settings")
        case .close: send("close")
        case .reconnect: send("reconnect")
        case .disconnected, .stop:
            if case .disconnected = action {
                suspended = true
                send("disconnected")
            } else {
                suspended = false
            }
            state?.audience = nil
            refresh()
            report()
        }
    }

    func update(_ packet: Snapshot) {
        var next = state ?? CaptionState(scenes: packet.scenes)
        let venue = packet.status == nil && packet.venue != "Off" ? packet.venue : nil
        let active = packet.status != nil || venue != nil
        let ended = next.active && (!active || next.session != packet.session)
        if ended {
            next.audience = nil
            next.personalLanguages = []
            next.audienceLanguages = []
            findWhenShown = false
        }
        next.active = active
        next.venue = venue
        next.paused = packet.status == "Paused" || venue == "Paused" || venue == "Quiet"
        next.audioOnly = packet.status == "AudioOnly" || (venue != nil && !packet.venueLive)
        next.shown = packet.shown
        next.session = packet.session
        next.seq = packet.seq
        next.frame = next.active ? packet.frame : CaptionFrame(columns: [])
        next.scenes = packet.scenes
        let languages = packet.language.map { [$0] } ?? Locale.preferredLanguages
        let lang = Bundle.preferredLocalizations(from: Array(dictionaries.keys).sorted(), forPreferences: languages).first ?? "en"
        next.strings = dictionaries[lang] ?? dictionaries["en"] ?? [:]
        state = next
        refresh()
        if ended { report() }
    }

    private func refresh() {
        guard let state else { return }
        keepDisplayAwake(state.audience != nil)
        let visible = state.shown || state.audience != nil
        if visible != (status != nil) { menuVisible(visible) }
        panels.update(state)
        if findWhenShown && state.shown && !state.scenes.self_view.click_through {
            findWhenShown = false
            panels.recover()
        }
    }

    func request(_ request: Request) -> Bool {
        switch request.op {
        case "inspect": report()
        case "recover": find()
        case "stop": handle(.stop)
        case "present":
            guard state != nil, let scene = request.scene, ["Band", "Stage"].contains(scene),
                  let id = request.screen, let languages = request.selection,
                  displays.contains(where: { ($0["id"] as? NSNumber)?.uint32Value == id }) else { return false }
            state?.audienceLanguages = languages
            state?.audience = CaptionAudience(screen: id, scene: scene)
            suspended = false
            refresh()
            report()
        case "languages":
            guard state != nil, let audience = request.audience, let languages = request.selection else { return false }
            if audience { state?.audienceLanguages = languages }
            else { state?.personalLanguages = languages }
            refresh()
            report()
        default: return false
        }
        return true
    }

    private func find() {
        findWhenShown = true
        send("recover")
        refresh()
    }

    private static let menuIcon: NSImage? = {
        guard let url = Bundle.main.url(forResource: "ZuTalkTemplate", withExtension: "svg"),
              let icon = NSImage(contentsOf: url) else {
            return NSImage(systemSymbolName: "captions.bubble", accessibilityDescription: "ZuTalk")
        }
        icon.size = NSSize(width: 18, height: 18)
        icon.isTemplate = true
        icon.accessibilityDescription = "ZuTalk"
        return icon
    }()

    private func menuVisible(_ enabled: Bool) {
        if !enabled {
            if let status { NSStatusBar.system.removeStatusItem(status) }
            status = nil
            if let shortcut { UnregisterEventHotKey(shortcut) }
            if let handler { RemoveEventHandler(handler) }
            shortcut = nil
            handler = nil
            return
        }
        let item = NSStatusBar.system.statusItem(withLength: NSStatusItem.squareLength)
        item.button?.image = Self.menuIcon
        item.button?.toolTip = "ZuTalk"
        let menu = NSMenu()
        menu.delegate = self
        item.menu = menu
        status = item
        var event = EventTypeSpec(eventClass: OSType(kEventClassKeyboard), eventKind: UInt32(kEventHotKeyPressed))
        let result = InstallEventHandler(GetApplicationEventTarget(), { _, event, _ in
            guard let event else { return OSStatus(eventNotHandledErr) }
            var key = EventHotKeyID()
            let result = GetEventParameter(event, EventParamName(kEventParamDirectObject),
                EventParamType(typeEventHotKeyID), nil, MemoryLayout<EventHotKeyID>.size, nil, &key)
            guard result == noErr, key.signature == 0x5A54434C, key.id == 1 else { return OSStatus(eventNotHandledErr) }
            DispatchQueue.main.async { controller?.findFromShortcut() }
            return noErr
        }, 1, &event, nil, &handler)
        if result == noErr {
            let key = EventHotKeyID(signature: 0x5A54434C, id: 1)
            let code = RegisterEventHotKey(UInt32(kVK_ANSI_C), UInt32(cmdKey | controlKey | optionKey),
                key, GetApplicationEventTarget(), 0, &shortcut)
            if code != noErr { shortcut = nil }
        }
    }

    func findFromShortcut() {
        guard status != nil else { return }
        if state?.audience != nil && NSScreen.screens.count == 1 {
            handle(.stop)
        } else { find() }
    }

    func menuNeedsUpdate(_ menu: NSMenu) {
        guard let state else { return }
        menu.removeAllItems()
        func add(_ key: String, _ action: String, _ hint: Bool = false) {
            let suffix = hint && shortcut != nil ? "    ⌃⌥⌘C" : ""
            let item = menu.addItem(withTitle: (state.strings[key] ?? key) + suffix, action: #selector(selectItem(_:)), keyEquivalent: "")
            item.representedObject = action
            item.target = self
        }
        let sole = state.audience != nil && NSScreen.screens.count == 1
        if state.audience != nil { add("captions.stop_presentation", "stop", sole) }
        if !sole {
            add("captions.recover", "recover", true)
            if state.shown {
                let locked = state.scenes.self_view.click_through
                add(locked ? "captions.unlock_pass" : "captions.flag.pass", locked ? "unlock" : "lock")
                add("captions.close", "close")
            } else { add("captions.open", "open") }
        }
        add("captions.settings", "settings")
        if state.active && state.venue == nil {
            menu.addItem(.separator())
            add("mark", "mark")
            add(state.paused ? "resume" : "pause", state.paused ? "resume" : "pause")
            let stop = state.strings["stop"] ?? "Stop"
            let confirm = (state.strings["confirm"] ?? "{0}?").replacingOccurrences(of: "{0}", with: stop)
            let parent = menu.addItem(withTitle: stop, action: nil, keyEquivalent: "")
            let choices = NSMenu()
            let confirmItem = choices.addItem(withTitle: confirm, action: #selector(selectItem(_:)), keyEquivalent: "")
            confirmItem.target = self
            confirmItem.representedObject = "stopRecording"
            parent.submenu = choices
        }
    }

    @objc private func selectItem(_ item: NSMenuItem) {
        guard let op = item.representedObject as? String else { return }
        switch op {
        case "recover": find()
        case "stop": handle(.stop)
        default: send(op)
        }
    }

    private func keepDisplayAwake(_ enabled: Bool) {
        if enabled && presentationActivity == nil {
            presentationActivity = ProcessInfo.processInfo.beginActivity(options: .idleDisplaySleepDisabled, reason: "ZuTalk captions")
        } else if !enabled, let activity = presentationActivity {
            ProcessInfo.processInfo.endActivity(activity)
            presentationActivity = nil
        }
    }

    func shutdown() {
        keepDisplayAwake(false)
        NotificationCenter.default.removeObserver(self)
        menuVisible(false)
        panels.shutdown()
        state = nil
    }
}

@MainActor private var controller: CaptionController?

@_cdecl("zt_captions_start")
@MainActor public func start(_ bytes: UnsafePointer<UInt8>, _ count: Int, _ host: @escaping Host) -> Bool {
    guard let words = try? JSONDecoder().decode([String: [String: String]].self, from: Data(bytes: bytes, count: count)) else { return false }
    controller = CaptionController(words: words, host: host)
    return true
}

@_cdecl("zt_captions_update")
@MainActor public func update(_ bytes: UnsafePointer<UInt8>, _ count: Int) -> Bool {
    guard let controller, let packet = try? JSONDecoder().decode(Snapshot.self, from: Data(bytes: bytes, count: count)) else { return false }
    controller.update(packet)
    return true
}

@_cdecl("zt_captions_action")
@MainActor public func request(_ bytes: UnsafePointer<UInt8>, _ count: Int) -> Bool {
    guard let controller, let action = try? JSONDecoder().decode(Request.self, from: Data(bytes: bytes, count: count)) else { return false }
    return controller.request(action)
}

@_cdecl("zt_captions_end")
@MainActor public func shutdown() {
    controller?.shutdown()
    controller = nil
}

@_cdecl("zt_titles_supported")
public func ztTitlesSupported() -> Bool {
    if #available(macOS 14, *) { return true }
    return false
}

@_cdecl("zt_titles_available")
public func ztTitlesAvailable() -> Bool {
    let thermal = ProcessInfo.processInfo.thermalState
    guard thermal == .nominal || thermal == .fair else { return false }
    var pressure: Int32 = 0
    var size = MemoryLayout.size(ofValue: pressure)
    let result = sysctlbyname("kern.memorystatus_vm_pressure_level", &pressure, &size, nil, 0)
    return result != 0 || pressure <= 1
}
