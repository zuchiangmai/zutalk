import AppKit

@main
struct CanvasChecks {
    static func column(_ lang: String, _ text: String, previous: String? = nil, health: String = "Live") -> CaptionColumn {
        let lines = previous.map { [CaptionLine(text: $0, speaker: "")] } ?? []
        return CaptionColumn(language: lang, lines: lines, tail: CaptionLine(text: text, speaker: ""), health: CaptionHealth(is: health))
    }

    @MainActor static func main() {
        _ = NSApplication.shared
        let style = CaptionStyle(
            lines: 1, size: "Auto", font_px: 24, bg: "Solid", opacity: nil,
            light: false, sans: true, top: false, always_on_top: true,
            click_through: false, auto_hide: true, fullscreen: false, geometry: nil
        )
        var state = CaptionState(scenes: CaptionScenes(self_view: style, band: style, stage: style))
        state.strings = ["captions.review": "Review", "captions.follow_live": "Live", "reconnect": "Reconnect"]
        let panel = NSPanel(
            contentRect: NSRect(x: 0, y: 0, width: 520, height: 180),
            styleMask: [.borderless, .nonactivatingPanel], backing: .buffered, defer: false
        )
        var drawn: [UInt64] = []
        let view = CaptionCanvas { if case .drawn(_, let seq) = $0 { drawn.append(seq) } }
        panel.contentView = view

        func render(_ scene: String = "SelfView") -> String {
            view.update(state, scene: scene)
            view.layoutSubtreeIfNeeded()
            let bitmap = view.bitmapImageRepForCachingDisplay(in: view.bounds)!
            view.cacheDisplay(in: view.bounds, to: bitmap)
            return view.accessibilityValue() as? String ?? ""
        }
        func button(_ title: String) -> NSButton? {
            view.subviews.compactMap { $0 as? NSButton }.first { $0.toolTip == title }
        }

        precondition(render().contains("Waiting"))
        state.shown = true
        state.active = true
        state.seq = 5
        let first = column("en", "The river is quiet.", previous: "An older line.")
        let second = column("zh", "河面很平静。")
        state.frame = CaptionFrame(columns: [first, second])
        _ = render()
        button("Review")!.performClick(nil)
        state.frame = CaptionFrame(columns: [])
        precondition(render().contains("older"))
        view.wake()
        precondition(render().contains("Listening"))
        state.frame = CaptionFrame(columns: [first, second])
        state.personalLanguages = ["zh", "en"]
        state.audienceLanguages = ["en"]
        let live = render()
        precondition(live.hasPrefix("河面") && live.contains("river") && !live.contains("older"))
        button("Review")!.performClick(nil)
        state.seq = 6
        state.frame = CaptionFrame(columns: [column("en", "A changed sentence."), second])
        let held = render()
        precondition(held.contains("older") && !held.contains("changed") && drawn.last == 5)
        button("Live")!.performClick(nil)
        precondition(render().contains("changed") && drawn.last == 6)
        button("Review")!.performClick(nil)
        state.session += 1
        state.frame = CaptionFrame(columns: [column("en", "Different session."), second])
        precondition(render().contains("Different session."))
        precondition(!render("Band").contains("河面"))
        precondition(!view.subviews.contains { !$0.isHidden })
        state.audienceLanguages = ["fr"]
        precondition(!render("Stage").contains("session"))
        state.frame = CaptionFrame(columns: [column("en", "Words.", health: "Dead"), second])
        let warning = render()
        precondition(warning.contains("EN") && warning.contains("Disconnected") && warning.contains("河面"))
        precondition(button("Reconnect")?.isHidden == false)
        state.paused = true
        precondition(render().contains("paused"))
        state.paused = false
        state.venue = "Capturing"
        state.strings["venue.phase.Quiet"] = "Quiet hours"
        state.frame = CaptionFrame(columns: [first])
        precondition(render().contains("river"))
        state.venue = "Quiet"
        state.paused = true
        precondition(render().contains("Quiet hours"))
        state.venue = nil
        state.paused = false
        state.personalLanguages = []
        let long = String(repeating: "沿着河岸一直向前走", count: 5) + "终"
        state.frame = CaptionFrame(columns: [column("zh", long)])
        let lastLine = render()
        precondition(lastLine.hasSuffix("终") && lastLine.count < long.count)
        for text in ["มีน้ำในแม่น้ำ", "مرحبًا", "שלום!", "日が暮れた。", "hello 🌏"] {
            state.frame = CaptionFrame(columns: [column("und", text)])
            precondition(render().contains(text))
        }
        var silence = CaptionSilence()
        silence.observe([first], at: 1)
        silence.observe([first], at: 10)
        precondition(!silence.quiet(at: 10) && silence.quiet(at: 11))
        silence.observe([second], at: 12)
        precondition(!silence.quiet(at: 12))
    }
}
