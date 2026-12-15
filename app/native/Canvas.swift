import AppKit

struct CaptionSilence {
    private static let idleSeconds: TimeInterval = 10
    private var latest: [String] = []
    private(set) var deadline: TimeInterval?

    mutating func observe(_ columns: [CaptionColumn], at now: TimeInterval) {
        let words = columns.map { $0.tail?.text ?? $0.lines.last?.text ?? "" }
        guard latest != words else { return }
        latest = words
        deadline = words.contains { !$0.isEmpty } ? now + Self.idleSeconds : nil
    }

    func quiet(at now: TimeInterval) -> Bool {
        deadline.map { now >= $0 } ?? false
    }
}

private final class CaptionButton: NSButton {
    override func acceptsFirstMouse(for event: NSEvent?) -> Bool { true }
    override var needsPanelToBecomeKey: Bool { false }
}

@MainActor
final class CaptionCanvas: NSView {
    private let action: (CaptionAction) -> Void
    private let review = CaptionButton()
    private let settings = CaptionButton()
    private let lock = CaptionButton()
    private let close = CaptionButton()
    private let reconnect = CaptionButton()
    private var state: CaptionState?
    private var scene = ""
    private var personal: Bool { scene == "SelfView" }
    private var columns: [CaptionColumn] = []
    private var held: [CaptionColumn]?
    private var hovered = false
    private var silence = CaptionSilence()
    private var timer: Timer?
    private var drawn: UInt64?
    private(set) var isQuiet = false

    override var isFlipped: Bool { true }
    override var mouseDownCanMoveWindow: Bool { true }
    override func acceptsFirstMouse(for event: NSEvent?) -> Bool { true }

    init(action: @escaping (CaptionAction) -> Void) {
        self.action = action
        super.init(frame: .zero)
        setAccessibilityElement(true)
        setAccessibilityRole(.group)
        addTrackingArea(NSTrackingArea(
            rect: .zero, options: [.activeAlways, .inVisibleRect, .mouseEnteredAndExited],
            owner: self, userInfo: nil
        ))
        for button in [review, settings, lock, close, reconnect] {
            button.target = self
            button.action = #selector(performAction(_:))
            button.isBordered = false
            button.focusRingType = .none
            button.imagePosition = .imageOnly
            button.isHidden = true
            addSubview(button)
        }
    }

    required init?(coder: NSCoder) { nil }

    func update(_ state: CaptionState, scene: String) {
        let isPersonal = scene == "SelfView"
        let languages = isPersonal ? state.personalLanguages : state.audienceLanguages
        let filtered = languages.isEmpty ? state.frame.columns : languages.map { lang in
            state.frame.columns.first { $0.language == lang } ??
                CaptionColumn(language: lang, lines: [], tail: nil, health: CaptionHealth(is: "Live"))
        }
        let style = state.scenes.style(scene)
        let previousLanguages = isPersonal ? self.state?.personalLanguages : self.state?.audienceLanguages
        if self.scene != scene || self.state?.session != state.session || (isPersonal && self.state?.shown != state.shown) ||
            self.state?.active != state.active || previousLanguages != languages {
            held = nil
            silence = CaptionSilence()
            drawn = nil
        }
        if style.click_through || state.paused || state.audioOnly { held = nil }
        if style.click_through || !isPersonal { hovered = false }
        self.scene = scene
        self.state = state
        columns = filtered
        refresh()
    }

    override func mouseEntered(with event: NSEvent) {
        guard personal, state?.scenes.self_view.click_through == false else { return }
        hovered = true
        refresh()
    }

    override func mouseExited(with event: NSEvent) {
        hovered = false
        refresh()
    }

    override func scrollWheel(with event: NSEvent) {
        guard event.momentumPhase.isEmpty, event.scrollingDeltaY > 0, held == nil else { return }
        toggleReview()
    }

    private func toggleReview() {
        guard personal, let state, state.active, !state.paused, !state.audioOnly,
              !state.scenes.self_view.click_through else { return }
        held = held == nil ? columns : nil
        refresh()
    }

    @objc private func performAction(_ sender: NSButton) {
        switch sender {
        case review: toggleReview()
        case settings: action(.settings)
        case lock: action(.lock)
        case close: action(.close)
        case reconnect: action(.reconnect)
        default: break
        }
    }

    func wake() {
        silence = CaptionSilence()
        held = nil
        refresh()
    }

    @objc private func refresh() {
        guard let state else { return }
        let style = state.scenes.style(scene)
        let live = state.active && !state.paused && !state.audioOnly
        let healthy = columns.allSatisfy { $0.health.is == "Live" }
        let now = ProcessInfo.processInfo.systemUptime
        let before = silence.deadline
        silence.observe(live && style.auto_hide ? columns : [], at: now)
        if before != silence.deadline || timer?.isValid != true {
            timer?.invalidate()
            timer = nil
            if let deadline = silence.deadline, deadline > now {
                let wake = Timer(timeInterval: deadline - now, repeats: false) { [weak self] _ in
                    MainActor.assumeIsolated { self?.refresh() }
                }
                RunLoop.main.add(wake, forMode: .common)
                timer = wake
            }
        }
        let quiet = healthy && held == nil && !hovered && silence.quiet(at: now)
        if quiet != isQuiet {
            isQuiet = quiet
            alphaValue = quiet && scene != "Stage" ? 0 : 1
            if personal { window?.ignoresMouseEvents = quiet || style.click_through }
        }
        let show = personal && !style.click_through && (hovered || held != nil)
        let retry = personal && state.active && state.venue == nil && !style.click_through && !state.paused &&
            columns.contains { $0.health.is == "Dead" }
        func configure(_ button: NSButton, _ symbol: String, _ key: String, _ label: String, when visible: Bool) {
            button.isHidden = !visible
            let title = state.strings[key] ?? label
            if button.toolTip != title {
                button.toolTip = title
                button.setAccessibilityLabel(title)
                button.image = NSImage(systemSymbolName: symbol, accessibilityDescription: title)
            }
            button.contentTintColor = style.light ? .black : .white
        }
        configure(close, "xmark", "captions.close", "Close", when: show)
        configure(settings, "gearshape", "captions.settings", "Settings", when: show)
        configure(lock, "lock", "captions.flag.pass", "Lock", when: show)
        configure(reconnect, "arrow.clockwise", "reconnect", "Reconnect", when: retry)
        if held == nil {
            review.imagePosition = .imageOnly
            configure(review, "gobackward", "captions.review", "Review", when: show && live && !columns.isEmpty)
        } else {
            configure(review, "forward.end.fill", "captions.follow_live", "Jump to latest", when: show)
            review.imagePosition = .imageLeading
            review.attributedTitle = NSAttributedString(
                string: review.toolTip ?? "",
                attributes: [.font: NSFont.systemFont(ofSize: 12, weight: .semibold),
                             .foregroundColor: style.light ? NSColor.black : NSColor.white]
            )
        }
        needsLayout = true
        needsDisplay = true
    }

    override func layout() {
        super.layout()
        var right = bounds.maxX - 8
        for button in [close, lock, settings, reconnect, review] where !button.isHidden {
            let width: CGFloat = button == review && held != nil ? min(right - 8, button.fittingSize.width + 6) : 28
            right -= width + 1
            button.frame = NSRect(x: right, y: 3, width: width, height: 26)
        }
    }

    override func draw(_ dirtyRect: NSRect) {
        guard let state, bounds.width > 0, bounds.height > 0 else { return }
        let style = state.scenes.style(scene)
        let background = style.light ? NSColor.white : NSColor(srgbRed: 0.004, green: 0.165, blue: 0.122, alpha: 1)
        let foreground = style.light ? NSColor.black : NSColor.white
        let preset: CGFloat = style.bg == "Clear" ? 0.42 : (style.bg == "Half" ? 0.72 : 0.94)
        let opacity = style.opacity.map { CGFloat($0) / 100 } ?? preset
        background.withAlphaComponent(scene == "Stage" ? 1 : opacity).setFill()
        let radius: CGFloat = personal ? 16 : 0
        NSBezierPath(roundedRect: bounds, xRadius: radius, yRadius: radius).fill()
        guard !isQuiet else { setAccessibilityValue(""); return }
        let pad = min(52, max(14, bounds.width * 0.026))
        let top: CGFloat = personal ? 32 : 10
        let area = NSRect(x: pad, y: top, width: bounds.width - 2 * pad, height: bounds.height - top - 10)
        var visible: [String] = []
        if let status = statusMessage(state) {
            let size = min(32, max(14, area.height * 0.16))
            visible = [CaptionText.draw([status], in: area, color: foreground, size: size, sans: true, limit: 2, centered: true)]
        } else {
            let snapshot = held ?? columns
            let lanes = laneRects(count: snapshot.count, area: area)
            for (i, lane) in lanes.enumerated() {
                let secondary = i % 2 == 1
                let accent = style.light
                    ? NSColor(srgbRed: 0, green: 0.416, blue: 0.278, alpha: 1)
                    : NSColor(srgbRed: 0.557, green: 0.949, blue: 0.769, alpha: 1)
                let color = secondary ? accent : foreground
                let adjusted = fontSize(in: lane, style: style) * (personal && secondary ? 0.88 : 1)
                let current = columns.first { $0.language == snapshot[i].language } ?? snapshot[i]
                let visibleText = drawColumn(snapshot[i], current, in: lane, color: color, size: adjusted, style: style)
                if !visibleText.isEmpty { visible.append(visibleText) }
            }
        }
        setAccessibilityValue(visible.joined(separator: "\n"))
        if held == nil && drawn != state.seq {
            drawn = state.seq
            action(.drawn(scene: scene, seq: state.seq))
        }
    }

    private func statusMessage(_ state: CaptionState) -> String? {
        if let venue = state.venue {
            if state.paused { return state.strings["venue.phase." + venue] ?? venue }
            if state.audioOnly { return state.strings["live.not_started"] ?? "Captions off" }
        }
        if !state.active { return state.strings["viewer.waiting"] ?? "Waiting to start" }
        if state.paused { return state.strings["live.captions_paused"] ?? "Captions paused" }
        if state.audioOnly { return state.strings["viewer.error_title"] ?? "Captions unavailable" }
        if held == nil && columns.allSatisfy({ $0.lines.isEmpty && $0.tail == nil && $0.health.is == "Live" }) {
            return state.strings["listening"] ?? "Listening for speech…"
        }
        return nil
    }

    private func laneRects(count: Int, area: NSRect) -> [NSRect] {
        guard count > 0 else { return [] }
        let across = scene == "Band" ? count : (count > 2 ? 2 : 1)
        let down = (count + across - 1) / across
        let gap: CGFloat = 12
        let width = (area.width + gap) / CGFloat(across) - gap
        let height = area.height / CGFloat(down)
        return (0..<count).map { index in
            let x = area.minX + CGFloat(index % across) * (width + gap)
            let y = area.minY + CGFloat(index / across) * height
            return NSRect(x: x, y: y, width: width, height: height)
        }
    }

    private func fontSize(in rect: NSRect, style: CaptionStyle) -> CGFloat {
        let scale: CGFloat = style.size == "Small" ? 0.85 : (style.size == "Large" ? 1.22 : 1)
        let rows = CGFloat(max(1, min(8, style.lines)))
        let automatic = min(rect.width / 16, rect.height / (1.55 * rows)) * scale
        let preferred = style.font_px.map { CGFloat($0) } ?? max(16, automatic.rounded(.down))
        return max(10, min(preferred, 160, rect.height / 1.55, rect.width / 2))
    }

    private func drawColumn(
        _ snapshot: CaptionColumn, _ current: CaptionColumn, in area: NSRect,
        color: NSColor, size: CGFloat, style: CaptionStyle
    ) -> String {
        var rect = area
        var warning = ""
        let health = current.health.is
        if health != "Live" {
            let fallback = health == "Dead" ? "Disconnected" : (health == "Slow" ? "Slow" : "Stalled")
            let title = state?.strings["health." + health] ?? fallback
            warning = current.language.uppercased() + " · " + title
            let tagHeight = min(rect.height, max(20, rect.height / 5))
            let tag = NSRect(x: rect.minX, y: rect.minY, width: rect.width, height: tagHeight)
            let ink = style.light ? NSColor.brown : NSColor.systemYellow
            _ = CaptionText.draw([warning], in: tag, color: ink, size: min(22, tagHeight / 1.4), sans: true, limit: 1)
            rect.origin.y += tagHeight
            rect.size.height -= tagHeight
            if rect.height < size * 1.2 || (health == "Dead" && held == nil) { return warning }
        }
        let all = snapshot.lines + (snapshot.tail.map { [$0] } ?? [])
        let speakers = Set(all.map(\.speaker).filter { !$0.isEmpty })
        let parts = all.compactMap { line -> String? in
            let text = line.text.trimmingCharacters(in: .whitespacesAndNewlines)
            guard !text.isEmpty else { return nil }
            if speakers.count > 1 && !line.speaker.isEmpty { return line.speaker + " · " + text }
            return text
        }
        let words = CaptionText.draw(parts, in: rect, color: color, size: size, sans: style.sans,
                                     limit: style.lines, previous: held != nil, language: snapshot.language)
        return warning.isEmpty ? words : warning + "\n" + words
    }
}

@MainActor
private enum CaptionText {
    static func draw(_ parts: [String], in rect: NSRect, color: NSColor, size: CGFloat,
                     sans: Bool, limit: Int, previous: Bool = false, language: String? = nil, centered: Bool = false) -> String {
        guard !parts.isEmpty, rect.width > 0, rect.height > 0 else { return "" }
        let regular = NSFont.systemFont(ofSize: size, weight: .medium)
        let font = sans ? regular : NSFont(name: "Kaiti SC", size: size) ?? NSFont(name: "Georgia", size: size) ?? regular
        let storage = NSTextStorage()
        let manager = NSLayoutManager()
        let container = NSTextContainer(size: NSSize(width: rect.width, height: .greatestFiniteMagnitude))
        container.lineFragmentPadding = 0
        manager.addTextContainer(container)
        storage.addLayoutManager(manager)
        let lines = parts.suffix(limit + (previous ? 1 : 0))
        let paragraph = NSMutableParagraphStyle()
        paragraph.alignment = centered ? .center : .natural
        if let language, NSParagraphStyle.defaultWritingDirection(forLanguage: language) == .rightToLeft {
            paragraph.baseWritingDirection = .rightToLeft
            paragraph.alignment = .right
        }
        for index in lines.indices {
            let last = index == lines.index(before: lines.endIndex)
            let ink = last || previous ? color : color.withAlphaComponent(0.72)
            let text = lines[index] + (last ? "" : "\n")
            storage.append(NSAttributedString(string: text, attributes: [.font: font, .foregroundColor: ink, .paragraphStyle: paragraph]))
        }
        let glyphs = manager.glyphRange(for: container)
        var rows: [(NSRange, NSRect)] = []
        manager.enumerateLineFragments(forGlyphRange: glyphs) { _, used, _, range, _ in
            rows.append((range, used))
        }
        if previous && rows.count > 1 { rows.removeLast() }
        guard let last = rows.last else { return "" }
        var first = last
        for row in rows.suffix(limit).reversed() {
            guard last.1.maxY - row.1.minY <= rect.height else { break }
            first = row
        }
        let visible = NSUnionRange(first.0, last.0)
        let offset = centered ? rect.midY - (first.1.minY + last.1.maxY) / 2 : rect.maxY - last.1.maxY
        let origin = NSPoint(x: rect.minX, y: offset)
        NSGraphicsContext.saveGraphicsState()
        NSBezierPath(rect: rect).addClip()
        manager.drawGlyphs(forGlyphRange: visible, at: origin)
        NSGraphicsContext.restoreGraphicsState()
        let characters = manager.characterRange(forGlyphRange: visible, actualGlyphRange: nil)
        return (storage.string as NSString).substring(with: characters).trimmingCharacters(in: .whitespacesAndNewlines)
    }
}
