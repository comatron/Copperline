// SPDX-License-Identifier: GPL-3.0-or-later
//
// Presentation deadline test: with display sync on, how long before a
// refresh must a picture be handed over to appear in it? A frame loop that
// computes each frame as late as possible needs this number. See README.md.

import AppKit
import CoreVideo
import Metal
import QuartzCore

struct Link {
    var vsyncTicks: UInt64 = 0
    var periodSeconds = 1.0 / 60.0
    var lostFocus = false
}

let lock = NSLock()
var link = Link()
func locked<T>(_ body: () -> T) -> T {
    lock.lock()
    defer { lock.unlock() }
    return body()
}

var timebase = mach_timebase_info_data_t()
mach_timebase_info(&timebase)
func ticks(_ seconds: Double) -> UInt64 {
    UInt64(seconds * 1e9 * Double(timebase.denom) / Double(timebase.numer))
}
func seconds(_ t: UInt64) -> Double {
    Double(t) * Double(timebase.numer) / Double(timebase.denom) / 1e9
}

/// Sleep most of the way, then spin for precision.
func wait(until target: UInt64) {
    let spin = ticks(0.0005)
    if target > mach_absolute_time() + spin {
        mach_wait_until(target - spin)
    }
    while mach_absolute_time() < target {}
}

struct Samples {
    var acquire: [Double] = []  // waiting for a free drawable
    var late: [Double] = []     // handed over after the chosen moment
    var offset: [Double] = []   // on screen minus the aimed-at refresh
    var unreported = 0
}

/// "min / middle / 95 %" of a list of times, in milliseconds.
func spread(_ values: [Double]) -> String {
    if values.isEmpty { return "keine Werte" }
    let v = values.sorted()
    return String(format: "%.2f / %.2f / %.2f ms", v[0] * 1000, v[v.count / 2] * 1000,
                  v[min(v.count - 1, v.count * 95 / 100)] * 1000)
}

/// One step's results. Presented handlers still running for an earlier step
/// write into that step's object, not into this one.
final class Step {
    private let guardLock = NSLock()
    private var samples = Samples()
    func record(_ body: (inout Samples) -> Void) {
        guardLock.lock()
        body(&samples)
        guardLock.unlock()
    }
    func taken() -> Samples {
        guardLock.lock()
        defer { guardLock.unlock() }
        return samples
    }
}

final class Renderer {
    let layer: CAMetalLayer
    let queue: MTLCommandQueue
    var lastAim: UInt64 = 0
    var frame = 0

    init(layer: CAMetalLayer, device: MTLDevice) {
        self.layer = layer
        queue = device.makeCommandQueue()!
    }

    /// Hand one picture over `lead` seconds before a refresh, one picture per
    /// emulated NTSC frame: every refresh at 60 Hz, every second at 120 Hz.
    func picture(lead: Double, into step: Step?) {
        let asked = mach_absolute_time()
        guard let drawable = layer.nextDrawable(),
              let commands = queue.makeCommandBuffer() else { return }
        let acquire = seconds(mach_absolute_time() - asked)
        let pass = MTLRenderPassDescriptor()
        pass.colorAttachments[0].texture = drawable.texture
        pass.colorAttachments[0].loadAction = .clear
        pass.colorAttachments[0].storeAction = .store
        // A slowly breathing grey: something to see, nothing that flashes.
        frame += 1
        let grey = 0.12 + 0.05 * sin(Double(frame) * 0.03)
        pass.colorAttachments[0].clearColor = MTLClearColorMake(grey, grey, grey + 0.02, 1)
        guard let encoder = commands.makeRenderCommandEncoder(descriptor: pass) else { return }
        encoder.endEncoding()

        let (base, periodSeconds) = locked { (link.vsyncTicks, link.periodSeconds) }
        let period = ticks(periodSeconds)
        let every = UInt64(max(1, (1.0 / periodSeconds / 60.0).rounded()))
        // The first refresh that is both far enough away and a whole frame
        // after the previous one.
        var earliest = mach_absolute_time() + ticks(lead + 0.0003)
        if lastAim != 0 { earliest = max(earliest, lastAim + period * every - period / 2) }
        var aim = base
        if aim < earliest { aim += ((earliest - aim + period - 1) / period) * period }
        while aim >= earliest + period { aim -= period }
        lastAim = aim
        let handOver = aim - ticks(lead)
        wait(until: handOver)
        let late = seconds(mach_absolute_time() - handOver)
        let aimed = seconds(aim)
        if let step = step {
            drawable.addPresentedHandler { shown in
                let at = shown.presentedTime
                step.record { s in
                    if at > 0 { s.offset.append(at - aimed) } else { s.unreported += 1 }
                }
            }
        }
        commands.present(drawable)
        commands.commit()
        step?.record { s in
            s.acquire.append(acquire)
            s.late.append(late)
        }
    }

    func run() {
        while locked({ link.vsyncTicks }) == 0 { usleep(1000) }
        let warm = mach_absolute_time()
        while seconds(mach_absolute_time() - warm) < 5.0 {
            autoreleasepool { picture(lead: 0.006, into: nil) }
        }
        let periodSeconds = locked { link.periodSeconds }
        print(String(format: "Bildschirm %.2f Hz, Auffrischung %.2f ms",
                     1.0 / periodSeconds, periodSeconds * 1000))
        let leads: [Double] = [12, 10, 8, 7, 6, 5, 4, 3, 2, 1]
        for drawables in [3, 2] {
            layer.maximumDrawableCount = drawables
            for lead in leads {
                let step = Step()
                locked { link.lostFocus = false }
                let began = mach_absolute_time()
                while seconds(mach_absolute_time() - began) < 3.5 {
                    // The first half second lets the queue settle.
                    let counted = seconds(mach_absolute_time() - began) >= 0.5
                    autoreleasepool { picture(lead: lead / 1000, into: counted ? step : nil) }
                }
                usleep(200_000)
                report(step.taken(), drawables: drawables, lead: lead)
                lastAim = 0
            }
        }
        print("\nMessung fertig. Das Programm beendet sich selbst.")
        fflush(stdout)
        DispatchQueue.main.async { exit(0) }
    }

    func report(_ s: Samples, drawables: Int, lead: Double) {
        let period = locked { link.periodSeconds }
        var counts = [0, 0, 0, 0]  // earlier, aimed, one later, two or more later
        for value in s.offset {
            let n = Int((value / period).rounded())
            counts[min(3, max(0, n + 1))] += 1
        }
        let total = max(1, s.offset.count)
        let percent = counts.map { $0 * 100 / total }
        let focus = locked { link.lostFocus } ? "  (Fenster war nicht vorn)" : ""
        print(String(format: "FRIST Puffer %d, Vorlauf %.0f ms:", drawables, lead) + focus)
        print("   Anzeige minus Ziel (min / mitte / 95 %): " + spread(s.offset))
        print("   früher \(percent[0]) %, im Ziel \(percent[1]) %, 1 später \(percent[2]) %, "
              + "2+ später \(percent[3]) %  (\(s.offset.count) gemeldet, \(s.unreported) ohne Zeit)")
        print("   Warten auf Puffer: " + spread(s.acquire))
        print("   Übergabe zu spät:  " + spread(s.late))
        fflush(stdout)
    }
}

final class MetalView: NSView {
    let metal = CAMetalLayer()
    override func makeBackingLayer() -> CALayer { metal }
    func resizeDrawable() {
        let size = convertToBacking(bounds.size)
        if size.width > 0 && size.height > 0 { metal.drawableSize = size }
    }
    override func setFrameSize(_ newSize: NSSize) {
        super.setFrameSize(newSize)
        resizeDrawable()
    }
    override func viewDidChangeBackingProperties() {
        super.viewDidChangeBackingProperties()
        metal.contentsScale = window?.backingScaleFactor ?? 1
        resizeDrawable()
    }
}

guard let device = MTLCreateSystemDefaultDevice(), let screen = NSScreen.main else {
    print("Kein Metal-Gerät oder Bildschirm gefunden.")
    exit(1)
}

let app = NSApplication.shared
app.setActivationPolicy(.regular)
let window = NSWindow(contentRect: screen.frame, styleMask: [.titled, .closable, .resizable],
                      backing: .buffered, defer: false)
window.title = "Copperline Fristtest"
window.collectionBehavior = [.fullScreenPrimary]
let view = MetalView(frame: screen.frame)
view.metal.device = device
view.metal.pixelFormat = .bgra8Unorm
view.metal.framebufferOnly = true
view.metal.isOpaque = true
view.metal.maximumDrawableCount = 3
view.metal.displaySyncEnabled = true
view.wantsLayer = true
window.contentView = view
window.makeKeyAndOrderFront(nil)
app.activate(ignoringOtherApps: true)
window.toggleFullScreen(nil)
view.resizeDrawable()

let displayID = (screen.deviceDescription[NSDeviceDescriptionKey("NSScreenNumber")] as? NSNumber)?
    .uint32Value ?? CGMainDisplayID()
var maybeLink: CVDisplayLink?
CVDisplayLinkCreateWithCGDisplay(displayID, &maybeLink)
guard let displayLink = maybeLink else {
    print("Kein Bildschirmtakt verfügbar.")
    exit(1)
}
CVDisplayLinkSetOutputHandler(displayLink) { _, _, output, _, _ in
    let stamp = output.pointee
    locked {
        link.vsyncTicks = stamp.hostTime
        if stamp.videoTimeScale > 0 && stamp.videoRefreshPeriod > 0 {
            link.periodSeconds = Double(stamp.videoRefreshPeriod) / Double(stamp.videoTimeScale)
        }
    }
    return kCVReturnSuccess
}
CVDisplayLinkStart(displayLink)

NotificationCenter.default.addObserver(forName: NSApplication.didResignActiveNotification,
                                       object: nil, queue: nil) { _ in
    locked { link.lostFocus = true }
}
NSEvent.addLocalMonitorForEvents(matching: .keyDown) { event in
    if event.keyCode == 53 || event.keyCode == 12 { exit(0) } // Esc, Q
    return nil
}

print("\n  Automatische Messung, gut eine Minute. Bitte nichts drücken\n  und nicht das Fenster wechseln.\n")
fflush(stdout)
let renderer = Renderer(layer: view.metal, device: device)
let thread = Thread { renderer.run() }
thread.qualityOfService = .userInteractive
thread.start()
app.run()
