// How many frames a second can a window actually put on the fastest
// attached screen?
//
//     swiftc -O tools/refresh/presents.swift -o /tmp/presents && /tmp/presents
//
// Opens a Metal window of traqueur's default size on the screen with the
// highest refresh rate, draws a flat colour on every CVDisplayLink tick
// for four seconds, and reports when the frames reached the screen. This
// is the ceiling for any app on the machine as it is at that moment: if
// it reports fewer frames than the screen's rate, the window server is
// not keeping up (other animating windows, a very large desktop), and no
// change to traqueur will draw more.

import AppKit
import CoreVideo
import Metal
import QuartzCore

let app = NSApplication.shared
app.setActivationPolicy(.regular)
let screen = NSScreen.screens.max { $0.maximumFramesPerSecond < $1.maximumFramesPerSecond }!
let width: CGFloat = 1280, height: CGFloat = 800
let frame = NSRect(x: screen.frame.width / 2 - width / 2, y: screen.frame.height / 2 - height / 2, width: width, height: height)
let window = NSWindow(contentRect: frame, styleMask: [.titled], backing: .buffered, defer: false, screen: screen)
window.title = "counting presented frames"

let device = MTLCreateSystemDefaultDevice()!
let layer = CAMetalLayer()
layer.device = device
layer.pixelFormat = .bgra8Unorm
layer.isOpaque = true
layer.contentsScale = screen.backingScaleFactor
layer.drawableSize = CGSize(width: width * screen.backingScaleFactor, height: height * screen.backingScaleFactor)
let view = NSView(frame: NSRect(x: 0, y: 0, width: width, height: height))
view.wantsLayer = true
view.layer = layer
window.contentView = view
window.orderFrontRegardless()
app.activate(ignoringOtherApps: true)

let queue = device.makeCommandQueue()!
let lock = NSLock()
var presented = [CFTimeInterval]()
var draws = 0

func draw() {
    guard let drawable = layer.nextDrawable() else { return }
    draws += 1
    let pass = MTLRenderPassDescriptor()
    pass.colorAttachments[0].texture = drawable.texture
    pass.colorAttachments[0].loadAction = .clear
    pass.colorAttachments[0].clearColor = MTLClearColor(red: Double(draws % 2) * 0.1, green: 0.1, blue: 0.2, alpha: 1)
    pass.colorAttachments[0].storeAction = .store
    let buffer = queue.makeCommandBuffer()!
    buffer.makeRenderCommandEncoder(descriptor: pass)!.endEncoding()
    drawable.addPresentedHandler { shown in
        lock.lock()
        presented.append(shown.presentedTime)
        lock.unlock()
    }
    buffer.present(drawable)
    buffer.commit()
}

var link: CVDisplayLink?
let id = screen.deviceDescription[NSDeviceDescriptionKey("NSScreenNumber")] as! CGDirectDisplayID
CVDisplayLinkCreateWithCGDisplay(id, &link)
CVDisplayLinkSetOutputHandler(link!) { _, _, _, _, _ in
    draw()
    return kCVReturnSuccess
}
CVDisplayLinkStart(link!)

DispatchQueue.main.asyncAfter(deadline: .now() + 4) {
    CVDisplayLinkStop(link!)
    lock.lock()
    let times = presented.filter { $0 > 0 }.sorted()
    lock.unlock()
    let refresh = 1.0 / Double(screen.maximumFramesPerSecond)
    var onTime = 0, late = 0
    for index in 1..<max(times.count, 1) {
        if times[index] - times[index - 1] < refresh * 1.5 { onTime += 1 } else { late += 1 }
    }
    let span = (times.last ?? 0) - (times.first ?? 0)
    let rate = span > 0 ? Double(times.count - 1) / span : 0
    print("\(screen.localizedName), \(screen.maximumFramesPerSecond) Hz:")
    print("  frames presented a second   \(Int(rate.rounded()))")
    print("  one refresh after the last  \(onTime)")
    print("  later than that             \(late)")
    exit(0)
}
app.run()
