import SwiftUI

/// Scoped to one signed-in library. The core owns image permissions, format and size limits.
@MainActor
final class TVArtwork {
    private let cache = NSCache<NSString, UIImage>()
    private var requests: [String: Task<UIImage?, Never>] = [:]
    private let connection: TVConnection

    init(_ connection: TVConnection) {
        self.connection = connection
        cache.totalCostLimit = 48 * 1024 * 1024
    }

    private struct Picture: Decodable {
        struct Refusal: Decodable { let code: String }
        let jpeg: Data?
        let error: Refusal?
    }
    private struct Background: Decodable { let images: [String: Data] }
    private struct Selection: Decodable { let item: String }

    func choose(_ id: String) async -> String? {
        guard let data = await connection.ask(library: ["choose": ["item": "jellyfin.video." + id]]) else { return nil }
        return (try? JSONDecoder().decode(Selection.self, from: data))?.item
    }

    func image(_ id: String, wide: Bool) async -> UIImage? {
        let key = (wide ? "wide:" : "cover:") + id
        if let hit = cache.object(forKey: key as NSString) { return hit }
        if let existing = requests[key] { return await existing.value }
        // A background must never wait for an entire shelf of posters.
        while requests.count >= (wide ? 4 : 3) {
            do { try await Task.sleep(for: .milliseconds(40)) } catch { return nil }
            if let hit = cache.object(forKey: key as NSString) { return hit }
            if let existing = requests[key] { return await existing.value }
        }
        guard !Task.isCancelled else { return nil }
        let request = Task { () -> UIImage? in
            let bytes: Data?
            if wide {
                guard let data = await connection.ask(library: ["backdrop": ["item": id]]),
                      let picture = try? JSONDecoder().decode(Picture.self, from: data) else { return nil }
                if picture.error?.code == "bad_request" {
                    // Older cores know the image only through the ordered player queue.
                    guard let item = await choose(id), !Task.isCancelled else { return nil }
                    let reply = await connection.requestData(["action": "backdrop", "id": item], as: Background.self)
                    bytes = reply?.images[item]
                } else {
                    bytes = picture.jpeg
                }
            } else {
                let path = "/v1/artwork?id=jellyfin." + id.replacingOccurrences(of: "-", with: "")
                guard let data = await connection.ask(library: ["artwork": ["path": path]]) else { return nil }
                bytes = (try? JSONDecoder().decode(Picture.self, from: data))?.jpeg
            }
            guard let bytes, let image = UIImage(data: bytes) else { return nil }
            return await image.byPreparingForDisplay() ?? image
        }
        requests[key] = request
        let result = await request.value
        requests[key] = nil
        if let result, let cg = result.cgImage {
            cache.setObject(result, forKey: key as NSString, cost: cg.bytesPerRow * cg.height)
        }
        return result
    }
}

struct TVPicture: View {
    let artwork: TVArtwork
    let id: String
    var wide = false
    var enabled = true
    @State private var image: UIImage?
    @Environment(\.accessibilityReduceMotion) private var reduced

    var body: some View {
        GeometryReader { bounds in
            if let image {
                Image(uiImage: image).resizable().scaledToFill()
                    .frame(width: bounds.size.width, height: bounds.size.height).clipped()
                    .accessibilityHidden(true)
            }
        }
        .task(id: id) {
            if wide {
                do { try await Task.sleep(for: .milliseconds(300)) } catch { return }
            } else { image = nil }
            var next = enabled ? await artwork.image(id, wide: wide) : nil
            guard !Task.isCancelled else { return }
            if wide && next == nil && enabled { next = await artwork.image(id, wide: false) }
            guard !Task.isCancelled else { return }
            withAnimation(reduced ? nil : .easeOut(duration: 0.22)) { image = next }
        }
    }
}
