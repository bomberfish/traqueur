// How often does macOS call a display link on the fastest attached screen?
//
//     swift tools/refresh/ticks.swift
//
// Opens a small window on the screen with the highest refresh rate for
// three seconds and counts the callbacks of three frame sources:
//
//   * a view's CADisplayLink, as GPUI uses on macOS 14 and later;
//   * the same, asked for the screen's full rate;
//   * a CVDisplayLink for that screen, as GPUI used before.
//
// On a 240 Hz screen (macOS 27) the first two report about 120 a second
// and the third about 240: which is why traqueur paces its frames with
// CVDisplayLink when a screen faster than 120 Hz is attached.

import AppKit
import CoreVideo

final class Counter: NSObject {
    var plain = 0, ranged = 0
    @objc func plainTick(_ link: CADisplayLink) { plain += 1 }
    @objc func rangedTick(_ link: CADisplayLink) { ranged += 1 }
}

let app = NSApplication.shared
app.setActivationPolicy(.accessory)
for screen in NSScreen.screens {
    print("screen: \(screen.localizedName), up to \(screen.maximumFramesPerSecond) Hz")
}
let screen = NSScreen.screens.max { $0.maximumFramesPerSecond < $1.maximumFramesPerSecond }!
let rate = Float(screen.maximumFramesPerSecond)
let frame = NSRect(x: screen.frame.width / 2 - 150, y: screen.frame.height / 2 - 50, width: 300, height: 100)
let window = NSWindow(contentRect: frame, styleMask: [.titled], backing: .buffered, defer: false, screen: screen)
window.title = "counting display link ticks"
window.orderFrontRegardless()

let counter = Counter()
let seconds = 3.0
DispatchQueue.main.asyncAfter(deadline: .now() + 0.5) {
    let view = window.contentView!
    let plain = view.displayLink(target: counter, selector: #selector(Counter.plainTick(_:)))
    plain.add(to: .main, forMode: .common)
    let ranged = view.displayLink(target: counter, selector: #selector(Counter.rangedTick(_:)))
    ranged.preferredFrameRateRange = CAFrameRateRange(minimum: rate, maximum: rate, preferred: rate)
    ranged.add(to: .main, forMode: .common)

    var link: CVDisplayLink?
    var video = 0
    let id = screen.deviceDescription[NSDeviceDescriptionKey("NSScreenNumber")] as! CGDirectDisplayID
    CVDisplayLinkCreateWithCGDisplay(id, &link)
    CVDisplayLinkSetOutputHandler(link!) { _, _, _, _, _ in
        video += 1
        return kCVReturnSuccess
    }
    CVDisplayLinkStart(link!)

    DispatchQueue.main.asyncAfter(deadline: .now() + seconds) {
        CVDisplayLinkStop(link!)
        print("on \(window.screen?.localizedName ?? "?"), ticks a second:")
        print("  CADisplayLink              \(Int(Double(counter.plain) / seconds))")
        print("  CADisplayLink asked for \(Int(rate))  \(Int(Double(counter.ranged) / seconds))")
        print("  CVDisplayLink              \(Int(Double(video) / seconds))")
        exit(0)
    }
}
app.run()
