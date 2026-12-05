// SPDX-License-Identifier: GPL-3.0-or-later
//
// Fullscreen tearing test: can a Mac show a new picture in the middle of a
// refresh, and can the moment be chosen? Both are needed for beam racing.
// See README.md.

import AppKit
import CoreVideo
import Metal
import QuartzCore

struct Settings {
    var mode = 1
    var vsync = false
    var phase = 0.5
    var drawables = 3
    var measuring = true
    var vsyncTicks: UInt64 = 0
    var periodSeconds = 1.0 / 60.0
}

let lock = NSLock()
var shared = Settings()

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

let shaderSource = """
#include <metal_stdlib>
using namespace metal;
struct Quad { float4 rect; float4 color; };
struct Out { float4 position [[position]]; float4 color; };
vertex Out quad_vertex(uint i [[vertex_id]], constant Quad &q [[buffer(0)]]) {
    float2 unit = float2(i & 1, i >> 1);
    float2 p = q.rect.xy + unit * q.rect.zw;
    Out o;
    o.position = float4(p.x * 2.0 - 1.0, 1.0 - p.y * 2.0, 0.0, 1.0);
    o.color = q.color;
    return o;
}
fragment float4 quad_fragment(Out in [[stage_in]]) { return in.color; }
"""

/// What happened to the second picture of each refresh.
struct Samples {
    var acquire: [Double] = []   // time spent waiting for a free drawable
    var late: [Double] = []      // handed over after its chosen moment
    var delay: [Double] = []     // chosen moment to on screen, as macOS reports
    var unreported = 0           // pictures macOS gave no screen time for
}

let sampleLock = NSLock()
var samples = Samples()

func record(_ body: (inout Samples) -> Void) {
    sampleLock.lock()
    body(&samples)
    sampleLock.unlock()
}

func takeSamples() -> Samples {
    sampleLock.lock()
    defer { sampleLock.unlock() }
    let taken = samples
    samples = Samples()
    return taken
}

/// "min / middle / 95 %" of a list of times, in milliseconds.
func spread(_ values: [Double]) -> String {
    if values.isEmpty { return "keine Werte" }
    let v = values.sorted()
    return String(format: "%.2f / %.2f / %.2f ms", v[0] * 1000, v[v.count / 2] * 1000,
                  v[min(v.count - 1, v.count * 95 / 100)] * 1000)
}

struct Quad {
    var rect: SIMD4<Float>
    var color: SIMD4<Float>
}

final class Renderer {
    let layer: CAMetalLayer
    let queue: MTLCommandQueue
    let pipeline: MTLRenderPipelineState

    init(layer: CAMetalLayer, device: MTLDevice) throws {
        self.layer = layer
        queue = device.makeCommandQueue()!
        let library = try device.makeLibrary(source: shaderSource, options: nil)
        let descriptor = MTLRenderPipelineDescriptor()
        descriptor.vertexFunction = library.makeFunction(name: "quad_vertex")
        descriptor.fragmentFunction = library.makeFunction(name: "quad_fragment")
        descriptor.colorAttachments[0].pixelFormat = layer.pixelFormat
        pipeline = try device.makeRenderPipelineState(descriptor: descriptor)
    }

    /// One picture, drawn but not yet handed over: dark background, one
    /// vertical bar, status marks. Waiting for a free drawable happens here,
    /// ahead of the chosen moment.
    func prepare(barAt x: Double, settings: Settings) -> (MTLCommandBuffer, CAMetalDrawable, Double)? {
            let asked = mach_absolute_time()
            guard let drawable = layer.nextDrawable(),
                  let commands = queue.makeCommandBuffer() else { return nil }
            let acquire = seconds(mach_absolute_time() - asked)
            let pass = MTLRenderPassDescriptor()
            pass.colorAttachments[0].texture = drawable.texture
            pass.colorAttachments[0].loadAction = .clear
            pass.colorAttachments[0].storeAction = .store
            pass.colorAttachments[0].clearColor = MTLClearColorMake(0.06, 0.06, 0.08, 1)
            guard let encoder = commands.makeRenderCommandEncoder(descriptor: pass) else { return nil }
            encoder.setRenderPipelineState(pipeline)
            var quads = [Quad(rect: SIMD4(Float(x), 0, 0.025, 1), color: SIMD4(0.85, 0.85, 0.85, 1))]
            // Green: VSync off. Red: VSync on.
            let state: SIMD4<Float> = settings.vsync ? SIMD4(0.8, 0.1, 0.1, 1) : SIMD4(0.1, 0.7, 0.2, 1)
            quads.append(Quad(rect: SIMD4(0.02, 0.04, 0.025, 0.04), color: state))
            // One or two yellow marks: the test number.
            for n in 0..<settings.mode {
                quads.append(Quad(rect: SIMD4(0.055 + Float(n) * 0.02, 0.04, 0.012, 0.04),
                                  color: SIMD4(0.9, 0.75, 0.1, 1)))
            }
            for var quad in quads {
                encoder.setVertexBytes(&quad, length: MemoryLayout<Quad>.stride, index: 0)
                encoder.drawPrimitives(type: .triangleStrip, vertexStart: 0, vertexCount: 4)
            }
            encoder.endEncoding()
            return (commands, drawable, acquire)
    }

    func present(barAt x: Double, settings: Settings) {
        guard let (commands, drawable, _) = prepare(barAt: x, settings: settings) else { return }
        commands.present(drawable)
        commands.commit()
    }

    /// Two pictures in one refresh: the bar left at the refresh, right
    /// `phase` of a refresh later.
    func presentSplit(settings: Settings) {
        guard let (first, firstDrawable, _) = prepare(barAt: 0.25, settings: settings) else { return }
        let period = ticks(settings.periodSeconds)
        // The link's stamp is the refresh it is preparing, which can be
        // more than one ahead: take the very next one.
        var base = locked { shared.vsyncTicks }
        let now = mach_absolute_time()
        if base <= now { base += ((now - base) / period + 1) * period }
        if base > now + period { base -= ((base - now - 1) / period) * period }
        wait(until: base)
        first.present(firstDrawable)
        first.commit()
        guard let (second, secondDrawable, acquire) = prepare(barAt: 0.72, settings: settings) else { return }
        let target = base + ticks(settings.periodSeconds * settings.phase)
        wait(until: target)
        let late = seconds(mach_absolute_time() - target)
        let chosen = seconds(target)
        secondDrawable.addPresentedHandler { shown in
            let at = shown.presentedTime
            record { s in
                if at > 0 { s.delay.append(at - chosen) } else { s.unreported += 1 }
            }
        }
        second.present(secondDrawable)
        second.commit()
        record { s in
            s.acquire.append(acquire)
            s.late.append(late)
        }
    }

    func run() {
        // The automatic measurement: (drawables, phase), five seconds each,
        // after the fullscreen animation has settled.
        let steps: [(Int, Double)] = [(3, 0.25), (3, 0.5), (3, 0.75), (2, 0.25), (2, 0.5), (2, 0.75)]
        let start = mach_absolute_time()
        var step = -1
        var reported = start
        var pictures = 0
        while true {
            autoreleasepool {
                let now = mach_absolute_time()
                var settings = locked { shared }
                if settings.measuring {
                    let wanted = Int((seconds(now - start) - 3.0) / 5.0 + 1.0) - 1
                    if seconds(now - start) >= 3.0 && wanted != step {
                        if step >= 0 { report(settings: settings, pictures: pictures, span: seconds(now - reported)) }
                        step = wanted
                        _ = takeSamples()
                        reported = now
                        pictures = 0
                        locked {
                            if step < steps.count {
                                shared.mode = 2
                                shared.vsync = false
                                shared.drawables = steps[step].0
                                shared.phase = steps[step].1
                            } else {
                                shared.measuring = false
                                shared.drawables = 3
                                shared.phase = 0.5
                            }
                        }
                        if step >= steps.count {
                            print("\nMessung fertig. Mit Esc beenden und die Datei protokoll.txt schicken.\n")
                            fflush(stdout)
                        }
                        settings = locked { shared }
                    }
                }
                if layer.displaySyncEnabled != settings.vsync {
                    layer.displaySyncEnabled = settings.vsync
                }
                if layer.maximumDrawableCount != settings.drawables {
                    layer.maximumDrawableCount = settings.drawables
                }
                if settings.mode == 1 {
                    // A bar sweeping across the screen, as many pictures as it takes.
                    let t = seconds(mach_absolute_time() - start)
                    present(barAt: (t * 0.6).truncatingRemainder(dividingBy: 1.0), settings: settings)
                    pictures += 1
                    if !settings.vsync { usleep(700) }
                } else if settings.vsyncTicks != 0 {
                    presentSplit(settings: settings)
                    pictures += 2
                } else {
                    usleep(1000)
                }
                let after = mach_absolute_time()
                if !settings.measuring && seconds(after - reported) >= 3.0 {
                    report(settings: settings, pictures: pictures, span: seconds(after - reported))
                    reported = after
                    pictures = 0
                }
            }
        }
    }

    func report(settings: Settings, pictures: Int, span: Double) {
        let s = takeSamples()
        print(String(format: "%@Test %d, VSync %@, Puffer %d, Trennlinie %.0f %%: %.0f Bilder/s, Bildschirm %.1f Hz",
                     settings.measuring ? "MESSUNG " : "", settings.mode, settings.vsync ? "an" : "aus",
                     settings.drawables, settings.phase * 100, Double(pictures) / span,
                     1.0 / settings.periodSeconds))
        if settings.mode == 2 {
            print("   Warten auf Puffer (min / mitte / 95 %): " + spread(s.acquire))
            print("   Übergabe zu spät  (min / mitte / 95 %): " + spread(s.late))
            print("   bis zum Schirm    (min / mitte / 95 %): " + spread(s.delay)
                  + "  (\(s.delay.count) gemeldet, \(s.unreported) ohne Zeit)")
        }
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
window.title = "Copperline Risstest"
window.collectionBehavior = [.fullScreenPrimary]
let view = MetalView(frame: screen.frame)
view.metal.device = device
view.metal.pixelFormat = .bgra8Unorm
view.metal.framebufferOnly = true
view.metal.isOpaque = true
view.metal.maximumDrawableCount = 3
view.metal.displaySyncEnabled = false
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
guard let link = maybeLink else {
    print("Kein Bildschirmtakt verfügbar.")
    exit(1)
}
CVDisplayLinkSetOutputHandler(link) { _, _, output, _, _ in
    let stamp = output.pointee
    locked {
        shared.vsyncTicks = stamp.hostTime
        if stamp.videoTimeScale > 0 && stamp.videoRefreshPeriod > 0 {
            shared.periodSeconds = Double(stamp.videoRefreshPeriod) / Double(stamp.videoTimeScale)
        }
    }
    return kCVReturnSuccess
}
CVDisplayLinkStart(link)

NSEvent.addLocalMonitorForEvents(matching: .keyDown) { event in
    if event.keyCode == 53 || event.keyCode == 12 { // Esc, Q
        exit(0)
    }
    if locked({ shared.measuring }) { return nil }
    switch event.keyCode {
    case 49: // space
        locked { shared.mode = shared.mode == 1 ? 2 : 1 }
    case 9: // V
        locked { shared.vsync.toggle() }
    case 126: // up
        locked { shared.phase = max(0.05, shared.phase - 0.05) }
    case 125: // down
        locked { shared.phase = min(0.95, shared.phase + 0.05) }
    default:
        break
    }
    let s = locked { shared }
    print(String(format: "-> Test %d, VSync %@, Trennlinie bei %.0f %%",
                 s.mode, s.vsync ? "an" : "aus", s.phase * 100))
    fflush(stdout)
    return nil
}

do {
    let renderer = try Renderer(layer: view.metal, device: device)
    let thread = Thread { renderer.run() }
    thread.qualityOfService = .userInteractive
    thread.start()
} catch {
    print("Metal-Start fehlgeschlagen: \(error)")
    exit(1)
}

print("""

  Zuerst läuft etwa 35 Sekunden eine automatische Messung. Bitte warten.
  Danach:
  Leertaste: Test 1 / Test 2      V: VSync an/aus
  Pfeil hoch/runter: Trennlinie   Esc: beenden

""")
fflush(stdout)
app.run()
