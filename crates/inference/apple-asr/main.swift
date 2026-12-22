import AVFoundation
import Foundation
#if canImport(Speech)
import Speech
#endif

struct WordOut: Codable {
    let text: String
    let startMs: UInt64
    let endMs: UInt64
}

struct TranscribeOut: Codable {
    let locale: String
    let words: [WordOut]
}

struct StatusOut: Codable {
    let available: Bool
    let defaultLocale: String
    let supportedLocales: [String]
    let installedLocales: [String]
    let reason: String?
}

func emitJSON<T: Encodable>(_ value: T) {
    let encoder = JSONEncoder()
    if let data = try? encoder.encode(value), let s = String(data: data, encoding: .utf8) {
        print(s)
    }
}

func fail(_ msg: String) -> Never {
    FileHandle.standardError.write(Data((msg + "\n").utf8))
    exit(1)
}

func normalizeLocale(_ raw: String) -> Locale {
    let trimmed = raw.trimmingCharacters(in: .whitespacesAndNewlines)
    if trimmed.isEmpty || trimmed.caseInsensitiveCompare("auto") == .orderedSame {
        return Locale.current
    }
    switch trimmed.lowercased() {
    case "zh", "zh-cn", "zh_cn", "zh-hans", "zh_hans":
        return Locale(identifier: "zh_CN")
    case "zh-tw", "zh_tw", "zh-hant", "zh_hant":
        return Locale(identifier: "zh_TW")
    case "zh-hk", "zh_hk":
        return Locale(identifier: "zh_HK")
    case "en", "en-us", "en_us":
        return Locale(identifier: "en_US")
    case "ja", "ja-jp", "ja_jp":
        return Locale(identifier: "ja_JP")
    case "ko", "ko-kr", "ko_kr":
        return Locale(identifier: "ko_KR")
    default:
        return Locale(identifier: trimmed)
    }
}

@main
struct OpenCutAppleAsr {
    static func main() async {
        let args = CommandLine.arguments
        let cmd = args.count > 1 ? args[1] : "status"

        switch cmd {
        case "status":
            await runStatus()
        case "transcribe":
            guard args.count >= 3 else {
                fail("用法: opencut-apple-asr transcribe <wav_path> [locale]")
            }
            let wavPath = args[2]
            let langArg = args.count >= 4 ? args[3] : "auto"
            await runTranscribe(wavPath: wavPath, langArg: langArg)
        default:
            fail("未知子命令: \(cmd)")
        }
    }

    static func runStatus() async {
        #if canImport(Speech)
        if #available(macOS 26, *) {
            let supported = await SpeechTranscriber.supportedLocales
                .map(\.identifier)
                .sorted()
            let installed = await SpeechTranscriber.installedLocales
                .map(\.identifier)
                .sorted()
            let defLocale = (await SpeechTranscriber.supportedLocale(equivalentTo: Locale.current))?.identifier
                ?? Locale.current.identifier
            emitJSON(StatusOut(
                available: !supported.isEmpty,
                defaultLocale: defLocale,
                supportedLocales: supported,
                installedLocales: installed,
                reason: supported.isEmpty ? "当前系统未检测到可用的 Apple SpeechTranscriber 语言支持" : nil
            ))
            return
        }
        #endif
        emitJSON(StatusOut(
            available: false,
            defaultLocale: Locale.current.identifier,
            supportedLocales: [],
            installedLocales: [],
            reason: "Apple 原生离线语音识别（SpeechAnalyzer）需要 macOS 26 或更高版本"
        ))
    }

    static func runTranscribe(wavPath: String, langArg: String) async {
        #if canImport(Speech)
        if #available(macOS 26, *) {
            do {
                let target = normalizeLocale(langArg)
                let resolved: Locale
                if let matched = await SpeechTranscriber.supportedLocale(equivalentTo: target) {
                    resolved = matched
                } else if let sysMatched = await SpeechTranscriber.supportedLocale(equivalentTo: Locale.current) {
                    resolved = sysMatched
                } else {
                    fail("当前 Mac 不支持语言「\(target.identifier)」的离线语音识别")
                }

                let transcriber = SpeechTranscriber(
                    locale: resolved,
                    transcriptionOptions: [],
                    reportingOptions: [],
                    attributeOptions: [.audioTimeRange]
                )

                // 按语种按需安装系统级离线语音模型（系统共享，每台 Mac 仅下载一次）
                if let request = try await AssetInventory.assetInstallationRequest(supporting: [transcriber]) {
                    try await request.downloadAndInstall()
                }

                let url = URL(fileURLWithPath: wavPath)
                let audioFile = try AVAudioFile(forReading: url)
                let analyzer = SpeechAnalyzer(modules: [transcriber])

                let collect = Task { () -> [WordOut] in
                    var out: [WordOut] = []
                    for try await result in transcriber.results {
                        for run in result.text.runs {
                            guard let range = run.audioTimeRange else { continue }
                            let text = String(result.text[run.range].characters)
                                .trimmingCharacters(in: .whitespacesAndNewlines)
                            guard !text.isEmpty else { continue }
                            let sSec = max(0.0, range.start.seconds.isFinite ? range.start.seconds : 0.0)
                            let eSec = max(sSec, range.end.seconds.isFinite ? range.end.seconds : sSec)
                            let sMs = UInt64((sSec * 1000.0).rounded())
                            let eMs = max(sMs + 20, UInt64((eSec * 1000.0).rounded()))
                            out.append(WordOut(text: text, startMs: sMs, endMs: eMs))
                        }
                    }
                    return out
                }

                try await analyzer.start(inputAudioFile: audioFile, finishAfterFile: true)
                let words = try await collect.value.sorted {
                    if $0.startMs != $1.startMs { return $0.startMs < $1.startMs }
                    return $0.endMs < $1.endMs
                }

                emitJSON(TranscribeOut(locale: resolved.identifier, words: words))
                return
            } catch {
                fail("Apple SpeechAnalyzer 转写失败: \(error.localizedDescription)")
            }
        }
        #endif
        fail("Apple 原生离线语音识别需要 macOS 26 或更高版本")
    }
}
