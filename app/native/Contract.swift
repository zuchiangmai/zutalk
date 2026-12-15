import Foundation

struct CaptionRect: Codable, Equatable {
    let x, y, width, height: Int
}

struct CaptionStyle: Decodable, Equatable {
    let lines: Int
    let size: String
    let font_px: Int?
    let bg: String
    let opacity: Int?
    let light, sans, top, always_on_top, click_through, auto_hide, fullscreen: Bool
    let geometry: CaptionRect?
}

struct CaptionScenes: Decodable, Equatable {
    let self_view, band, stage: CaptionStyle

    func style(_ scene: String) -> CaptionStyle {
        switch scene {
        case "Band": return band
        case "Stage": return stage
        default: return self_view
        }
    }
}

struct CaptionLine: Decodable, Equatable {
    let text, speaker: String
}

struct CaptionHealth: Decodable, Equatable {
    let `is`: String
}

struct CaptionColumn: Decodable, Equatable {
    let language: String
    let lines: [CaptionLine]
    let tail: CaptionLine?
    let health: CaptionHealth
}

struct CaptionFrame: Decodable, Equatable {
    let columns: [CaptionColumn]
}

struct CaptionAudience: Codable, Equatable {
    let screen: UInt32
    let scene: String
}

struct CaptionState {
    var shown = false
    var active = false
    var venue: String?
    var paused = false
    var audioOnly = false
    var session: UInt64 = 0
    var seq: UInt64 = 0
    var frame = CaptionFrame(columns: [])
    var audience: CaptionAudience?
    var personalLanguages: [String] = []
    var audienceLanguages: [String] = []
    var scenes: CaptionScenes
    var strings: [String: String] = [:]
}

enum CaptionAction {
    case close, lock, settings, reconnect, disconnected, stop
    case geometry(CaptionRect)
    case drawn(scene: String, seq: UInt64)
}
