import AppKit

let root = URL(fileURLWithPath: CommandLine.arguments.last!)
let commands = root.appendingPathComponent("command")
let statePath = root.appendingPathComponent("state.json")
var sequence = 0
var events: [String: Int] = [:]
var left = 0
var right = 0
var commits = 0
var queued = 0
var rowHits: [String] = []
var wheel = 0
var clicks = 0
var drags = 0
var keys = 0
var lastClick = [Int]()
var target: ProbeWindow!
var secondary: ProbeWindow?
var editor: NSTextField!
var switched: NSTextField!
var rows: NSStackView!
var order = ["green", "red"]

func persist() {
    guard let target else { return }
    let data: [String: Any] = [
        "pid": ProcessInfo.processInfo.processIdentifier, "window": target.windowNumber,
        "secondary": secondary?.windowNumber ?? 0,
        "left": left, "right": right, "commits": commits, "queued": queued,
        "clicks": clicks, "drags": drags, "keys": keys, "lastClick": lastClick, "rows": rowHits, "events": events, "wheel": wheel,
        "text": editor.stringValue, "switched": switched.stringValue, "sequence": sequence
    ]
    if let bytes = try? JSONSerialization.data(withJSONObject: data, options: [.sortedKeys]) {
        try? bytes.write(to: statePath, options: .atomic)
    }
}

class ProbeWindow: NSWindow {
    override func sendEvent(_ event: NSEvent) {
        if event.type == .leftMouseDragged { drags += 1 }
        if event.type == .keyDown { keys += 1 }
        if event.type == .leftMouseDown && contentView?.bounds.contains(event.locationInWindow) == true {
            clicks += 1
            lastClick = [Int(event.locationInWindow.x), Int(event.locationInWindow.y)]
        }
        if [.leftMouseDown, .leftMouseUp, .rightMouseDown, .rightMouseUp, .scrollWheel, .keyDown, .keyUp].contains(event.type) {
            let type = String(describing: event.type)
            let key = "\(title):\(type)"
            events[key, default: 0] += 1
            if event.type == .rightMouseDown { right += 1 }
            if event.type == .scrollWheel { wheel += 1 }
            persist()
        }
        super.sendEvent(event)
    }
}

class Runner: NSObject, NSTextFieldDelegate {
    @objc func save(_ sender: NSButton) {
        left += 1
        queued += 1
        persist()
        DispatchQueue.main.asyncAfter(deadline: .now() + 0.45) {
            queued -= 1
            commits += 1
            persist()
        }
    }

    @objc func row(_ sender: NSButton) {
        rowHits.append(sender.identifier?.rawValue ?? "?")
        persist()
    }

    func controlTextDidChange(_ obj: Notification) { persist() }
}

let runner = Runner()
let app = NSApplication.shared
app.setActivationPolicy(CommandLine.arguments.contains("--background") ? .accessory : .regular)
target = ProbeWindow(contentRect: NSRect(x: 110,y: 160,width: 560,height: 420),
                     styleMask: [.titled, .closable, .resizable, .miniaturizable], backing: .buffered, defer: false)
target.isReleasedWhenClosed = false
target.title = "M4 Alpha"
let content = target.contentView!
func label(_ text: String, _ y: CGFloat) {
    let item = NSTextField(labelWithString: text)
    item.frame = NSRect(x: 24, y: y, width: 500, height: 28)
    content.addSubview(item)
}
label("ALPHA 8346 · primary window", 372)
editor = NSTextField(string: "")
editor.setAccessibilityLabel("Primary input")
editor.frame = NSRect(x: 24, y: 310, width: 512, height: 30)
editor.delegate = runner
content.addSubview(editor)
switched = NSTextField(string: "")
switched.setAccessibilityLabel("Secondary input")
switched.frame = NSRect(x: 24, y: 268, width: 512, height: 30)
switched.delegate = runner
content.addSubview(switched)
let save = NSButton(title: "Commit sample", target: runner, action: #selector(Runner.save))
save.frame = NSRect(x: 24, y: 215, width: 180, height: 32)
content.addSubview(save)
rows = NSStackView(frame: NSRect(x: 24, y: 96, width: 210, height: 90))
rows.orientation = .vertical
content.addSubview(rows)
func rebuildRows() {
    for item in rows.arrangedSubviews { rows.removeArrangedSubview(item); item.removeFromSuperview() }
    for id in order {
        let button = NSButton(title: "Apply", target: runner, action: #selector(Runner.row))
        button.identifier = NSUserInterfaceItemIdentifier(id)
        rows.addArrangedSubview(button)
    }
}
rebuildRows()

target.orderFrontRegardless()
target.makeFirstResponder(editor)
persist()
var lastCommand = ""
Timer.scheduledTimer(withTimeInterval: 0.04, repeats: true) { _ in
    guard let command = try? String(contentsOf: commands, encoding: .utf8), command != lastCommand else { return }
    lastCommand = command
    let parts = command.split(separator: " ", maxSplits: 1)
    guard let n = parts.first.flatMap({ Int($0) }), parts.count == 2 else { return }
    switch parts[1] {
    case "quit":
        app.terminate(nil)
    case "replace":
        let old = target!
        let frame = old.frame
        let controls = old.contentView
        old.contentView = nil
        old.close()
        target = ProbeWindow(contentRect: old.contentRect(forFrameRect: frame), styleMask: old.styleMask, backing: .buffered, defer: false)
        target.isReleasedWhenClosed = false
        target.title = old.title
        target.contentView = controls
        target.orderFrontRegardless()
        target.makeFirstResponder(editor)
    case "move":
        target.setFrameOrigin(NSPoint(x: target.frame.origin.x + 65, y: target.frame.origin.y + 28))
    case "resize":
        target.setContentSize(NSSize(width: 620, height: 450))
    case "beta":
        if secondary == nil {
            let beta = ProbeWindow(contentRect: NSRect(x: 220, y: 220, width: 560, height: 420),
                                   styleMask: [.titled, .closable], backing: .buffered, defer: false)
            beta.isReleasedWhenClosed = false
            beta.title = "M4 Beta"
            let mark = NSTextField(labelWithString: "BETA 9371 · decoy window")
            mark.frame = NSRect(x: 24, y: 360, width: 500, height: 32)
            beta.contentView?.addSubview(mark)
            secondary = beta
        }
        secondary?.orderFrontRegardless()
    case "beta-close":
        secondary?.close()
        secondary = nil
    case "reorder":
        order.reverse()
        rebuildRows()
    case "focus-second":
        target.makeFirstResponder(switched)
    case "focus-first":
        target.makeFirstResponder(editor)
    case "activate":
        app.activate(ignoringOtherApps: true)
        target.makeKeyAndOrderFront(nil)
    case "minimize":
        target.miniaturize(nil)
    case "restore":
        target.deminiaturize(nil)
        target.orderFrontRegardless()
    default:
        break
    }
    sequence = n
    persist()
}
app.run()
