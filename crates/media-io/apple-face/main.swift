import Foundation
import Vision
import ImageIO

// 用法: opencut-face <png...>；每张图输出一行 JSON：[[x,y,w,h],...]（归一化，原点左上）
@main
struct OpenCutFace {
    static func main() {
        for path in CommandLine.arguments.dropFirst() {
            var faces: [[Double]] = []
            let url = URL(fileURLWithPath: path) as CFURL
            if let src = CGImageSourceCreateWithURL(url, nil),
               let img = CGImageSourceCreateImageAtIndex(src, 0, nil) {
                let req = VNDetectFaceRectanglesRequest()
                let handler = VNImageRequestHandler(cgImage: img, options: [:])
                try? handler.perform([req])
                for obs in req.results ?? [] {
                    let b = obs.boundingBox
                    faces.append([b.origin.x, 1.0 - b.origin.y - b.size.height, b.size.width, b.size.height])
                }
            }
            let data = try! JSONSerialization.data(withJSONObject: faces)
            print(String(data: data, encoding: .utf8)!)
        }
    }
}
