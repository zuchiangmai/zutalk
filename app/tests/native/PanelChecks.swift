import AppKit

@main
enum PanelChecks {
    @MainActor
    static func main() {
        let primary = PanelScreen(id: 7,
                                  frame: CGRect(x: 0, y: 0, width: 1512, height: 982),
                                  visible: CGRect(x: 0, y: 30, width: 1512, height: 926), scale: 2)
        let projector = PanelScreen(id: 11,
                                    frame: CGRect(x: -1920, y: -98, width: 1920, height: 1080),
                                    visible: CGRect(x: -1920, y: -98, width: 1920, height: 1055), scale: 1)
        let screens = [primary, projector]
        precondition(PanelScreen.personal(screens, active: 11, excluding: nil) == projector)
        precondition(PanelScreen.personal(screens, active: 11, excluding: 11) == primary)
        precondition(PanelScreen.personal([primary], active: 7, excluding: 7) == nil)
        precondition(PanelScreen.personal([], active: nil, excluding: nil) == nil)
        precondition(PanelScreen.personal([primary], active: 11, excluding: nil) == primary)
        let restored = CGRect(x: 306, y: 72, width: 900, height: 220)
        let legacy = CaptionRect(x: 612, y: 1380, width: 1800, height: 440)
        precondition(primary.pixels(restored, primaryTop: 982) == legacy)
        precondition(primary.personalFrame(saved: legacy, screens: screens) == restored)
        let left = CGRect(x: -1410, y: -50, width: 900, height: 220)
        let saved = projector.pixels(left, primaryTop: 982)
        precondition(saved == CaptionRect(x: -1410, y: 812, width: 900, height: 220))
        precondition(projector.personalFrame(saved: saved, screens: screens) == left)
        let following = primary.personalFrame(saved: saved, screens: screens)
        precondition(primary.visible.contains(following))
        precondition(following.size == left.size)
        precondition(primary.visible.contains(primary.personalFrame(saved: saved, screens: [primary])))
        let giant = CaptionRect(x: -16384, y: -16384, width: 16384, height: 16384)
        precondition(primary.visible.contains(primary.personalFrame(saved: giant, screens: screens)))
        let top = projector.audienceFrame(stage: false, top: true)
        let bottom = projector.audienceFrame(stage: false, top: false)
        precondition(top.maxY == projector.visible.maxY && bottom.minY == projector.visible.minY)
        precondition(top.width == projector.visible.width && top.height == bottom.height)
        precondition(projector.audienceFrame(stage: true, top: false) == projector.frame)
        _ = NSApplication.shared
        let personal = CaptionPanel(personal: true) { _ in }
        let audience = CaptionPanel(personal: false) { _ in }
        for panel in [personal, audience] {
            precondition(panel.styleMask.contains(.nonactivatingPanel))
            precondition(!panel.isVisible && !panel.canBecomeKey && !panel.canBecomeMain)
            precondition(!panel.canHide && !panel.hidesOnDeactivate)
            precondition(panel.collectionBehavior.contains([.canJoinAllSpaces, .fullScreenAuxiliary]))
        }
        precondition(personal.styleMask.contains(.resizable) && personal.isMovableByWindowBackground)
        precondition(audience.ignoresMouseEvents && !audience.styleMask.contains(.resizable))
        personal.privateScreen = primary
        precondition(primary.visible.contains(personal.constrainFrameRect(left, to: nil)))
        let style = CaptionStyle(lines: 2, size: "Auto", font_px: nil, bg: "Solid", opacity: nil,
                                 light: false, sans: true, top: false, always_on_top: false,
                                 click_through: false, auto_hide: false, fullscreen: false, geometry: nil)
        var state = CaptionState(scenes: CaptionScenes(self_view: style, band: style, stage: style))
        var disconnected = 0
        let coordinator = CaptionPanels { event in
            if case .disconnected = event { disconnected += 1 }
        }
        state.audience = CaptionAudience(screen: UInt32.max, scene: "Stage")
        coordinator.update(state)
        coordinator.update(state)
        coordinator.recover()
        precondition(disconnected == 1)
        state.audience = nil
        coordinator.update(state)
        state.audience = CaptionAudience(screen: UInt32.max, scene: "Band")
        coordinator.update(state)
        precondition(disconnected == 2)
        if let screen = NSScreen.screens.first?.deviceDescription[NSDeviceDescriptionKey("NSScreenNumber")] as? NSNumber {
            state.audience = CaptionAudience(screen: screen.uint32Value, scene: "Band")
            coordinator.update(state)
            let band = NSApp.windows.compactMap { $0 as? CaptionPanel }.first { $0.isVisible }
            precondition(band?.level == .statusBar, "Legacy window settings must not lower the audience strip")
            state.audience = nil
            state.shown = true
            coordinator.update(state)
            let own = NSApp.windows.compactMap { $0 as? CaptionPanel }.first { $0.isVisible }
            precondition(own?.level == .normal, "Keep the personal window preference")
        }
        coordinator.shutdown()
        state.audience = CaptionAudience(screen: 0, scene: "Stage")
        coordinator.update(state)
        coordinator.recover()
        precondition(disconnected == 2 && !NSApp.windows.contains(where: { $0.isVisible }))
    }
}
