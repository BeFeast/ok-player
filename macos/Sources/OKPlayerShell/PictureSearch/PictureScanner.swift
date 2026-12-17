import AVFoundation
import COKPCore
import Vision

/// Images and observations only live in the open sheet. Rust chooses the
/// sampling budget and ranks evidence. Vision never sees a future frame.
struct PictureObservation: Encodable {
    let time: Double
    let text: String
    let labels: String
    let distance: Float?
}

struct VisualSearchFrame: Identifiable {
    var id: Double { observation.time }
    let image: CGImage
    let observation: PictureObservation
}

struct PictureQuery: Encodable {
    let through: Double
    let query: String
    let similar: Bool
    let frames: [PictureObservation]

    func results() -> [Int] {
        guard let data = try? JSONEncoder().encode(self) else { return [] }
        return String(decoding: data, as: UTF8.self).withCString { json in
            (try? SessionClient.decode([Int].self, from: okp_picture_results(json))) ?? []
        }
    }
}

enum PictureScanner {
    enum Failure: Error { case noVideo, visionUnavailable }

    static func times(through: Double, recent: Bool) throws -> [Double] {
        try SessionClient.decode([Double].self, from: okp_picture_times(through, recent))
    }

    private static func readFrame(_ generator: AVAssetImageGenerator, at time: Double, through: Double)
        -> (CGImage, Double)? {
        let request = CMTime(seconds: time, preferredTimescale: 60_000)
        var actual = CMTime.invalid
        guard let image = try? generator.copyCGImage(at: request, actualTime: &actual),
              actual.seconds.isFinite, actual.seconds >= 0, actual.seconds <= through else { return nil }
        return (image, actual.seconds)
    }

    static func inspect(_ image: CGImage, time: Double, reference: VNFeaturePrintObservation?) throws -> VisualSearchFrame {
        let ocr = VNRecognizeTextRequest()
        ocr.recognitionLevel = .accurate
        ocr.automaticallyDetectsLanguage = true
        ocr.minimumTextHeight = 0.032
        let classify = VNClassifyImageRequest()
        let printRequest = VNGenerateImageFeaturePrintRequest()
        let handler = VNImageRequestHandler(cgImage: image, options: [:])
        // A recognizer unavailable on this device need not disable the others.
        var readable = false
        for request in [ocr, classify, printRequest] as [VNRequest] {
            do {
                try handler.perform([request])
                readable = true
            } catch { continue }
        }
        guard readable else { throw Failure.visionUnavailable }
        let text = (ocr.results ?? []).compactMap { $0.topCandidates(1).first?.string }
            .joined(separator: "  ")
        let labels = (classify.results ?? []).filter { $0.confidence >= 0.22 }
            .prefix(6).map { $0.identifier.replacingOccurrences(of: "_", with: " ") }.joined(separator: " · ")
        var distance: Float?
        if let reference, let features = printRequest.results?.first {
            var value: Float = 0
            if (try? features.computeDistance(&value, to: reference)) != nil, value.isFinite {
                distance = value
            }
        }
        let observation = PictureObservation(time: time, text: String(text.prefix(1500)),
                                             labels: String(labels.prefix(400)), distance: distance)
        return VisualSearchFrame(image: image, observation: observation)
    }

    /// Called from a detached task. Check for cancellation between frames.
    static func scan(file: URL, through: Double, recent: Bool,
                     progress: @escaping @MainActor (VisualSearchFrame?, Int, Int) -> Void) async throws {
        guard file.isFileURL else { throw Failure.noVideo }
        let times = try Self.times(through: through, recent: recent)
        let asset = AVURLAsset(url: file, options: [
            AVURLAssetReferenceRestrictionsKey: AVAssetReferenceRestrictions.forbidAll.rawValue
        ])
        let generator = AVAssetImageGenerator(asset: asset)
        generator.appliesPreferredTrackTransform = true
        generator.maximumSize = CGSize(width: 640, height: 480)
        generator.requestedTimeToleranceAfter = .zero
        generator.requestedTimeToleranceBefore = CMTime(seconds: 0.25, preferredTimescale: 600)
        var reference: VNFeaturePrintObservation?
        if let (image, _) = readFrame(generator, at: through, through: through) {
            let request = VNGenerateImageFeaturePrintRequest()
            try? VNImageRequestHandler(cgImage: image, options: [:]).perform([request])
            reference = request.results?.first
        }
        var seen = Set<Double>()
        for (index, time) in times.enumerated() {
            try Task.checkCancellation()
            let evidence = try autoreleasepool { () throws -> VisualSearchFrame? in
                guard let (image, actual) = readFrame(generator, at: time, through: through),
                      seen.insert(actual).inserted else { return nil }
                return try inspect(image, time: actual, reference: reference)
            }
            try Task.checkCancellation()
            await progress(evidence, index + 1, times.count)
        }
        if seen.isEmpty { throw Failure.noVideo }
    }
}
