// 预览回归测试的截图窗口：用系统 WebKit（与 App 同一引擎）打开测试页面，按页面要求截图。
// 用法：host <网址> <输出目录>。窗口放在桌面图标下面，不抢焦点、不挡操作。
import Cocoa
import WebKit

let outW = 320
let outH = 180

final class Host: NSObject, NSApplicationDelegate, WKScriptMessageHandlerWithReply {
    let url: URL
    let out: URL
    var window: NSWindow!
    var web: WKWebView!

    init(url: URL, out: URL) {
        self.url = url
        self.out = out
    }

    func applicationDidFinishLaunching(_: Notification) {
        let config = WKWebViewConfiguration()
        config.mediaTypesRequiringUserActionForPlayback = []
        config.websiteDataStore = .nonPersistent()
        config.userContentController.addScriptMessageHandler(self, contentWorld: .page, name: "host")
        web = WKWebView(frame: NSRect(x: 0, y: 0, width: 960, height: 540), configuration: config)
        // 窗口在桌面图标下面，会被判定为「看不见」而降频；关掉这个判定，行为与前台的 App 一致
        let occlusion = Selector(("_setWindowOcclusionDetectionEnabled:"))
        if web.responds(to: occlusion) {
            typealias Setter = @convention(c) (AnyObject, Selector, Bool) -> Void
            unsafeBitCast(web.method(for: occlusion), to: Setter.self)(web, occlusion, false)
        } else {
            print("{\"error\":\"无法关闭窗口遮挡检测\"}")
        }
        window = NSWindow(contentRect: web.frame, styleMask: [.borderless], backing: .buffered, defer: false)
        window.contentView = web
        window.level = NSWindow.Level(rawValue: Int(CGWindowLevelForKey(.desktopWindow)) - 1)
        window.ignoresMouseEvents = true
        window.orderFrontRegardless()
        web.load(URLRequest(url: url))
    }

    func userContentController(
        _: WKUserContentController, didReceive message: WKScriptMessage, replyHandler: @escaping (Any?, String?) -> Void
    ) {
        guard let body = message.body as? [String: Any], let kind = body["kind"] as? String else {
            return replyHandler(nil, "消息格式不对")
        }
        switch kind {
        case "snap":
            let name = body["name"] as? String ?? "frame"
            if body["screen"] as? Bool == true {
                guard let cg = onScreen() else { return replyHandler(nil, "取不到窗口画面") }
                do {
                    try rgba(cg).write(to: out.appendingPathComponent("\(name).rgba"))
                    replyHandler(true, nil)
                } catch {
                    replyHandler(nil, "\(error)")
                }
                return
            }
            let cfg = WKSnapshotConfiguration()
            cfg.afterScreenUpdates = body["fresh"] as? Bool ?? true
            web.takeSnapshot(with: cfg) { image, error in
                guard let cg = image?.cgImage(forProposedRect: nil, context: nil, hints: nil) else {
                    return replyHandler(nil, "截图失败：\(String(describing: error))")
                }
                do {
                    try self.rgba(cg).write(to: self.out.appendingPathComponent("\(name).rgba"))
                    replyHandler(true, nil)
                } catch {
                    replyHandler(nil, "\(error)")
                }
            }
        case "log":
            print(body["text"] as? String ?? "")
            fflush(stdout)
            replyHandler(true, nil)
        case "done":
            replyHandler(true, nil)
            exit(0)
        default:
            replyHandler(nil, "未知消息 \(kind)")
        }
    }

    /// 系统合成器里本窗口此刻的画面（即屏幕上实际显示的；只取自己的窗口，不需要录屏权限）
    func onScreen() -> CGImage? {
        typealias Capture = @convention(c) (CGRect, UInt32, UInt32, UInt32) -> Unmanaged<CGImage>?
        guard let f = dlsym(UnsafeMutableRawPointer(bitPattern: -2), "CGWindowListCreateImage") else { return nil }
        let includingWindow: UInt32 = 1 << 3
        let ignoreFraming: UInt32 = 1 << 0
        return unsafeBitCast(f, to: Capture.self)(.null, includingWindow, UInt32(window.windowNumber), ignoreFraming)?.takeRetainedValue()
    }

    /// 缩到比对用的小图，统一换算到 sRGB
    func rgba(_ image: CGImage) -> Data {
        let ctx = CGContext(
            data: nil, width: outW, height: outH, bitsPerComponent: 8, bytesPerRow: outW * 4,
            space: CGColorSpace(name: CGColorSpace.sRGB)!, bitmapInfo: CGImageAlphaInfo.noneSkipLast.rawValue)!
        ctx.interpolationQuality = .high
        ctx.draw(image, in: CGRect(x: 0, y: 0, width: outW, height: outH))
        return Data(bytes: ctx.data!, count: outW * outH * 4)
    }
}

let app = NSApplication.shared
app.setActivationPolicy(.accessory)
let host = Host(url: URL(string: CommandLine.arguments[1])!, out: URL(fileURLWithPath: CommandLine.arguments[2]))
app.delegate = host
app.run()
