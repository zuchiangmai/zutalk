import AppKit

struct PanelScreen: Equatable {
    let id: UInt32
    let frame, visible: CGRect
    let scale: CGFloat

    static func personal(_ screens: [Self], active: UInt32?, excluding audience: UInt32?) -> Self? {
        screens.first { $0.id == active && $0.id != audience } ?? screens.first { $0.id != audience }
    }

    func pixels(_ rect: CGRect, primaryTop: CGFloat) -> CaptionRect {
        CaptionRect(x: Int((rect.minX * scale).rounded()),
                    y: Int(((primaryTop - rect.maxY) * scale).rounded()),
                    width: Int((rect.width * scale).rounded()),
                    height: Int((rect.height * scale).rounded()))
    }

    func fitted(_ rect: CGRect) -> CGRect {
        let width = min(max(rect.width, 280), visible.width)
        let height = min(max(rect.height, 100), visible.height)
        return CGRect(x: min(max(rect.minX, visible.minX), visible.maxX - width),
                      y: min(max(rect.minY, visible.minY), visible.maxY - height),
                      width: width, height: height)
    }

    func personalFrame(saved: CaptionRect?, screens: [Self]) -> CGRect {
        let width = min(800, visible.width * 0.9)
        let initial = CGRect(x: visible.midX - width / 2, y: visible.minY + 44,
                             width: width, height: 196)
        guard let saved, let primary = screens.first else { return fitted(initial) }
        var best: (screen: Self, rect: CGRect, overlap: CGFloat)?
        for screen in screens {
            let scale = screen.scale
            let rect = CGRect(x: CGFloat(saved.x) / scale,
                              y: primary.frame.maxY - (CGFloat(saved.y) + CGFloat(saved.height)) / scale,
                              width: CGFloat(saved.width) / scale, height: CGFloat(saved.height) / scale)
            let intersection = rect.intersection(screen.frame)
            let overlap = intersection.width * intersection.height * scale * scale
            if !intersection.isNull && overlap > (best?.overlap ?? 0) {
                best = (screen, rect, overlap)
            }
        }
        guard let best else { return fitted(initial) }
        if best.screen.id == id { return fitted(best.rect) }
        var moved = best.rect
        let from = best.screen.visible
        moved.origin.x = visible.minX + (moved.minX - from.minX) / max(1, from.width - moved.width)
            * (visible.width - moved.width)
        moved.origin.y = visible.minY + (moved.minY - from.minY) / max(1, from.height - moved.height)
            * (visible.height - moved.height)
        return fitted(moved)
    }

    func audienceFrame(stage: Bool, top: Bool) -> CGRect {
        if stage { return frame }
        let height = min(visible.height, max(120, (visible.height * 0.2).rounded()))
        return CGRect(x: visible.minX, y: top ? visible.maxY - height : visible.minY,
                      width: visible.width, height: height)
    }
}

private extension NSScreen {
    var captionID: UInt32? {
        (deviceDescription[NSDeviceDescriptionKey("NSScreenNumber")] as? NSNumber)?.uint32Value
    }

    var captionDisplay: PanelScreen? {
        guard let id = captionID else { return nil }
        return PanelScreen(id: id, frame: frame, visible: visibleFrame, scale: backingScaleFactor)
    }
}

@MainActor
final class CaptionPanel: NSPanel {
    override var canBecomeKey: Bool { false }
    override var canBecomeMain: Bool { false }
    let canvas: CaptionCanvas
    var privateScreen: PanelScreen?

    init(personal: Bool, action: @escaping (CaptionAction) -> Void) {
        canvas = CaptionCanvas(action: action)
        var mask: NSWindow.StyleMask = [.borderless, .nonactivatingPanel]
        if personal { mask.insert(.resizable) }
        super.init(contentRect: CGRect(x: 0, y: 0, width: 640, height: 160),
                   styleMask: mask, backing: .buffered, defer: true)
        isReleasedWhenClosed = false
        isRestorable = false
        isOpaque = false
        backgroundColor = .clear
        hasShadow = false
        canHide = false
        hidesOnDeactivate = false
        worksWhenModal = true
        acceptsMouseMovedEvents = personal
        ignoresMouseEvents = !personal
        isMovableByWindowBackground = personal
        if personal { minSize = CGSize(width: 280, height: 100) }
        collectionBehavior = [.canJoinAllSpaces, .fullScreenAuxiliary, .ignoresCycle]
        if #available(macOS 13.0, *) { collectionBehavior.insert(.canJoinAllApplications) }
        contentView = canvas
    }

    override func constrainFrameRect(_ frameRect: NSRect, to screen: NSScreen?) -> NSRect {
        privateScreen?.fitted(frameRect) ?? frameRect
    }
}

@MainActor
final class CaptionPanels: NSObject, NSWindowDelegate {
    private let action: (CaptionAction) -> Void
    private var state: CaptionState?
    private var personal: CaptionPanel?
    private var audience: CaptionPanel?
    private var disconnected: UInt32?
    private var placements: [UInt32: CGRect] = [:]
    private var placing = false
    private var dragging = false
    private var pending: CaptionRect?
    private var escape: Any?
    private var stopped = false

    /// Wait for the last Space or app notification before reasserting the panel order.
    private let settleSeconds: TimeInterval = 0.16
    /// Coalesce a drag into one geometry update at the existing shell write cadence.
    private let saveSeconds: TimeInterval = 0.4

    init(action: @escaping (CaptionAction) -> Void) {
        self.action = action
        super.init()
        let workspace = NSWorkspace.shared.notificationCenter
        for event in [NSWorkspace.activeSpaceDidChangeNotification, NSWorkspace.didActivateApplicationNotification,
                      NSWorkspace.didWakeNotification, NSWorkspace.screensDidWakeNotification] {
            workspace.addObserver(self, selector: #selector(transition(_:)), name: event, object: nil)
        }
        NotificationCenter.default.addObserver(self, selector: #selector(displaysChanged(_:)),
            name: NSApplication.didChangeScreenParametersNotification, object: nil)
    }

    func update(_ next: CaptionState) {
        guard !stopped else { return }
        let previous = state
        state = next
        let destinationChanged = next.audience != previous?.audience
        if destinationChanged {
            disconnected = nil
            dragging = false
        }
        let reset = previous?.scenes.self_view.geometry != nil && next.scenes.self_view.geometry == nil
        if reset {
            cancelSave()
            placements.removeAll()
        }
        let before = previous?.scenes.self_view
        let style = next.scenes.self_view
        if reset || next.shown != previous?.shown || destinationChanged
            || style.always_on_top != before?.always_on_top || style.click_through != before?.click_through
            || next.scenes.band.top != previous?.scenes.band.top {
            place()
        } else {
            personal?.canvas.update(next, scene: "SelfView")
            if let output = next.audience { audience?.canvas.update(next, scene: output.scene) }
        }
    }

    func recover() {
        cancelSave()
        place(reset: true)
        personal?.canvas.wake()
    }

    func shutdown() {
        stopped = true
        state = nil
        NSObject.cancelPreviousPerformRequests(withTarget: self)
        NotificationCenter.default.removeObserver(self)
        NSWorkspace.shared.notificationCenter.removeObserver(self)
        watchEscape(false)
        dismiss(&personal)
        dismiss(&audience)
    }

    private func dismiss(_ panel: inout CaptionPanel?) {
        panel?.delegate = nil
        panel?.orderOut(nil)
        panel = nil
    }

    private func watchEscape(_ enabled: Bool) {
        if !enabled, let escape {
            NSEvent.removeMonitor(escape)
            self.escape = nil
        } else if enabled && escape == nil {
            escape = NSEvent.addLocalMonitorForEvents(matching: .keyDown) { [weak self] event in
                guard event.keyCode == 53, let self, self.audience != nil else { return event }
                self.action(.stop)
                return nil
            }
        }
    }

    @objc private func transition(_ note: Notification) {
        schedule()
    }

    private func schedule() {
        guard personal != nil || audience != nil else { return }
        NSObject.cancelPreviousPerformRequests(withTarget: self, selector: #selector(verify), object: nil)
        NSObject.cancelPreviousPerformRequests(withTarget: self, selector: #selector(settled), object: nil)
        perform(#selector(settled), with: nil, afterDelay: settleSeconds, inModes: [.common])
    }

    @objc private func settled() {
        place()
        perform(#selector(verify), with: nil, afterDelay: settleSeconds, inModes: [.common])
    }

    @objc private func verify() {
        func missing(_ panel: CaptionPanel?) -> Bool {
            guard let panel, !panel.canvas.isQuiet else { return false }
            return !panel.isVisible || !panel.isOnActiveSpace || !panel.occlusionState.contains(.visible)
        }
        if missing(audience) || (state?.scenes.self_view.always_on_top == true && missing(personal)) {
            place()
        }
    }

    @objc private func displaysChanged(_ note: Notification) {
        audience?.orderOut(nil)
        dragging = false
        place()
        schedule()
    }

    private func place(reset: Bool = false) {
        guard let state else { return }
        let screens = NSScreen.screens.compactMap(\.captionDisplay)
        placements = placements.filter { id, _ in screens.contains { $0.id == id } }
        let target = screens.first { $0.id == state.audience?.screen && $0.id != disconnected }
        let active = NSScreen.main?.captionID
        let view = PanelScreen.personal(screens, active: active, excluding: state.audience?.screen)
        watchEscape(target != nil && screens.count == 1 && state.audience?.scene == "Stage")
        if target == nil { dismiss(&audience) }
        if state.shown, let view {
            let panel = personal ?? CaptionPanel(personal: true, action: action)
            personal = panel
            panel.privateScreen = state.audience == nil ? nil : view
            let style = state.scenes.self_view
            if reset { placements[view.id] = view.personalFrame(saved: nil, screens: screens) }
            let rect = placements[view.id].map(view.fitted)
                ?? view.personalFrame(saved: style.geometry, screens: screens)
            let userMoving = panel.privateScreen == nil && (panel.inLiveResize || dragging)
            display(panel, rect: userMoving ? panel.frame : rect, state: state,
                    scene: "SelfView", front: reset || style.always_on_top)
        } else {
            dragging = false
            dismiss(&personal)
        }

        if let target, let output = state.audience {
            let panel = audience ?? CaptionPanel(personal: false, action: action)
            audience = panel
            let rect = target.audienceFrame(stage: output.scene == "Stage",
                                            top: state.scenes.style(output.scene).top)
            display(panel, rect: rect, state: state, scene: output.scene, front: true)
        } else if let output = state.audience, output.screen != disconnected {
            disconnected = output.screen
            action(.disconnected)
        }
    }

    private func display(_ panel: CaptionPanel, rect: CGRect, state: CaptionState, scene: String, front: Bool) {
        placing = true
        defer { placing = false }
        let style = state.scenes.style(scene)
        panel.delegate = self
        switch scene {
        case "Band": panel.level = .statusBar
        case "Stage": panel.level = .floating
        default: panel.level = style.always_on_top ? .statusBar : .normal
        }
        if panel.frame != rect { panel.setFrame(rect, display: false) }
        panel.canvas.update(state, scene: scene)
        panel.ignoresMouseEvents = scene == "Band" || (scene == "SelfView" && (style.click_through || panel.canvas.isQuiet))
        if front || !panel.isVisible { panel.orderFrontRegardless() }
        panel.displayIfNeeded()
    }

    func windowDidChangeScreen(_ notification: Notification) {
        guard !placing, let panel = notification.object as? CaptionPanel else { return }
        let wrongAudience = panel === audience && panel.screen?.captionID != state?.audience?.screen
        let wrongPrivate = panel === personal && panel.privateScreen != nil &&
            panel.screen?.captionID != panel.privateScreen?.id
        if (wrongAudience || wrongPrivate) && panel.isVisible {
            panel.orderOut(nil)
            dragging = false
            schedule()
        }
    }

    func windowWillMove(_ notification: Notification) {
        if !placing, NSEvent.pressedMouseButtons & 1 != 0, notification.object as? CaptionPanel === personal {
            dragging = true
            scheduleSave()
        }
    }

    func windowDidMove(_ notification: Notification) {
        guard !placing, let panel = notification.object as? CaptionPanel, panel === personal else { return }
        contain(panel)
        if dragging { remember(panel) }
    }

    func windowDidResize(_ notification: Notification) {
        guard !placing, let panel = notification.object as? CaptionPanel, panel === personal else { return }
        contain(panel)
    }

    private func contain(_ panel: CaptionPanel) {
        guard let privateScreen = panel.privateScreen, !privateScreen.visible.contains(panel.frame) else { return }
        placing = true
        panel.setFrame(privateScreen.fitted(panel.frame), display: true)
        placing = false
    }

    func windowDidEndLiveResize(_ notification: Notification) {
        guard let panel = notification.object as? CaptionPanel, panel === personal else { return }
        remember(panel)
    }

    private func remember(_ panel: CaptionPanel) {
        guard let screen = panel.privateScreen ?? panel.screen?.captionDisplay,
              let primary = NSScreen.screens.first else { return }
        let rect = screen.fitted(panel.frame)
        placements[screen.id] = rect
        pending = screen.pixels(rect, primaryTop: primary.frame.maxY)
        scheduleSave()
    }

    private func scheduleSave() {
        NSObject.cancelPreviousPerformRequests(withTarget: self, selector: #selector(save), object: nil)
        perform(#selector(save), with: nil, afterDelay: saveSeconds, inModes: [.common])
    }

    private func cancelSave() {
        NSObject.cancelPreviousPerformRequests(withTarget: self, selector: #selector(save), object: nil)
        pending = nil
        dragging = false
    }

    @objc private func save() {
        if dragging && NSEvent.pressedMouseButtons & 1 != 0 {
            scheduleSave()
            return
        }
        dragging = false
        guard let rect = pending else { return }
        pending = nil
        if rect != state?.scenes.self_view.geometry { action(.geometry(rect)) }
    }
}
