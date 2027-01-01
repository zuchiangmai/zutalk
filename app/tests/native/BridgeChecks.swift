import AppKit

@main
enum BridgeChecks {
    @MainActor private static var last: [String: Any] = [:]

    @MainActor static func main() throws {
        _ = NSApplication.shared
        let words = Data(#"{"en":{"captions.review":"Review"}}"#.utf8)
        let accepted = words.withUnsafeBytes { (raw: UnsafeRawBufferPointer) in
            start(raw.bindMemory(to: UInt8.self).baseAddress!, raw.count) { bytes, size in
                MainActor.assumeIsolated {
                    BridgeChecks.last = try! JSONSerialization.jsonObject(with: Data(bytes: bytes, count: size)) as! [String: Any]
                }
            }
        }
        precondition(accepted)
        let styles = try JSONSerialization.jsonObject(with: Data(CommandLine.arguments[1].utf8))
        func snapshot(_ venue: String, status: String? = nil, seconds: Int = 0, session: Int = 1, test: Bool = false) throws -> Bool {
            var packet: [String: Any] = [
                "input": "Mic", "micTest": test, "seconds": seconds,
                "scenes": styles, "shown": false, "seq": 3, "session": 0,
                "venue": venue, "venueLive": true,
                "frame": ["columns": [["language": "en", "lines": [], "health": ["is": "Live"],
                                        "tail": ["speaker": "", "text": "River"]]]]
            ]
            if let status {
                packet["status"] = status
                packet["session"] = session
            }
            let input = try JSONSerialization.data(withJSONObject: packet)
            return input.withUnsafeBytes { update($0.bindMemory(to: UInt8.self).baseAddress!, $0.count) }
        }
        func control(_ text: String) -> Bool {
            Data(text.utf8).withUnsafeBytes { request($0.bindMemory(to: UInt8.self).baseAddress!, $0.count) }
        }
        func item(_ menu: NSMenu, _ op: String) -> NSMenuItem? {
            menu.items.first { $0.representedObject as? String == op }
        }
        func invoke(_ menu: NSMenu, _ op: String) {
            let action = item(menu, op)!
            menu.performActionForItem(at: menu.index(of: action))
            precondition(last["op"] as? String == op)
        }
        let first = try snapshot("Off", status: "AudioOnly", seconds: 3)
        precondition(first && menuForChecks()?.button?.title == " 00:03")
        let initial = try snapshot("Off")
        precondition(initial)
        let idle = menuForChecks()!
        precondition(idle.button?.title == "")
        let commands = idle.menu!
        for op in ["showMain", "generalSettings", "settings", "start", "quit"] { invoke(commands, op) }
        precondition(item(commands, "pause") == nil)
        let checking = try snapshot("Off", test: true)
        precondition(checking && item(menuForChecks()!.menu!, "start") == nil)
        let running = try snapshot("Off", status: "AudioOnly", seconds: 75)
        precondition(running)
        let live = menuForChecks()!
        precondition(live.button?.title == " 01:15")
        let actions = live.menu!
        precondition(item(actions, "start") == nil)
        invoke(actions, "pause")
        let paused = try snapshot("Off", status: "Paused", seconds: 90)
        precondition(paused && menuForChecks()?.button?.title == " 01:15")
        invoke(actions, "resume")
        let resumed = try snapshot("Off", status: "Recording", seconds: 80)
        precondition(resumed && menuForChecks()?.button?.title == " 01:20")
        invoke(actions, "mark")
        precondition(item(actions, "quit") == nil)
        let choices = actions.items.compactMap { $0.submenu }
        let quit = choices.first { item($0, "confirmQuit") != nil }!
        quit.performActionForItem(at: 0)
        precondition(last["op"] as? String == "quit")
        let stop = choices.first { item($0, "stopRecording") != nil }!
        invoke(stop, "stopRecording")
        let next = try snapshot("Off", status: "Recording", seconds: 2, session: 2)
        precondition(next)
        _ = menuForChecks()
        last = [:]
        quit.performActionForItem(at: 0)
        stop.performActionForItem(at: 0)
        precondition(last.isEmpty)
        precondition(menuForChecks()?.button?.title == " 00:02")
        let finished = try snapshot("Off")
        precondition(finished && menuForChecks() === idle)
        precondition(idle.button?.title == "" && item(commands, "start") != nil)
        let restarted = try snapshot("Off", status: "Recording", seconds: 0, session: 3)
        precondition(restarted && menuForChecks()?.button?.title == " 00:00")
        let stopped = try snapshot("Off")
        precondition(stopped)
        let shown = control(#"{"op":"showMain"}"#)
        precondition(shown && last["op"] as? String == "showMain")
        let ready = try snapshot("Capturing")
        precondition(ready && control(#"{"op":"inspect"}"#))
        precondition(last["op"] as? String == "outputs" && last["audience"] is NSNull)
        precondition(!control(#"{"op":"present","scene":"SelfView","screen":1,"languages":[]}"#))
        precondition(!control(#"{"op":"present","scene":"Band","screen":4294967295,"languages":[]}"#))
        precondition(!control(#"{"op":"languages","audience":true,"languages":["en","en"]}"#))
        precondition(control(#"{"op":"languages","audience":true,"languages":["en"]}"#))
        precondition(last["audienceLanguages"] as? [String] == ["en"])
        let ended = try snapshot("Off")
        precondition(ended && last["audienceLanguages"] as? [String] == [])
        precondition(control(#"{"op":"recover"}"#) && last["op"] as? String == "recover")
        shutdown()
        precondition(!control(#"{"op":"inspect"}"#))
    }
}
