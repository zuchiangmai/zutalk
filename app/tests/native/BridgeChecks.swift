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
        func snapshot(_ venue: String) throws -> Bool {
            let packet: [String: Any] = [
                "scenes": styles, "shown": false, "seq": 3, "session": 0,
                "venue": venue, "venueLive": true,
                "frame": ["columns": [["language": "en", "lines": [], "health": ["is": "Live"],
                                        "tail": ["speaker": "", "text": "River"]]]]
            ]
            let input = try JSONSerialization.data(withJSONObject: packet)
            return input.withUnsafeBytes { update($0.bindMemory(to: UInt8.self).baseAddress!, $0.count) }
        }
        func control(_ text: String) -> Bool {
            Data(text.utf8).withUnsafeBytes { request($0.bindMemory(to: UInt8.self).baseAddress!, $0.count) }
        }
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
