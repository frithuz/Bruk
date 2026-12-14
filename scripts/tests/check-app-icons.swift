// Ask AppKit for the same bundle names and rendered icons Finder sees, without opening a window.
import AppKit

func icon(_ path: String, expectedName: String) -> Data {
    let url = URL(fileURLWithPath: path)
    guard let bundle = Bundle(url: url),
          bundle.object(forInfoDictionaryKey: "CFBundleDisplayName") as? String == expectedName,
          let image = NSWorkspace.shared.icon(forFile: path).tiffRepresentation else {
        fatalError("Missing name or icon for \(expectedName)")
    }
    return image
}

let release = icon(CommandLine.arguments[1], expectedName: "Bruk")
let dev = icon(CommandLine.arguments[2], expectedName: "Bruk Dev")
precondition(release != dev, "Bruk and Bruk Dev have the same icon")
