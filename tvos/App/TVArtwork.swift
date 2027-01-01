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

    private struct Picture: Decodable { let jpeg: Data }
    private struct Selection: Decodable { let item: String }

    func choose(_ id: String) async -> String? {
        guard let data = await connection.ask(library: ["choose": ["item": "jellyfin.video." + id]]) else { return nil }
        return (try? JSONDecoder().decode(Selection.self, from: data))?.item
    }

    func image(_ id: String, wide: Bool, tag: String? = nil) async -> UIImage? {
        let key = (wide ? "wide:" : "cover:") + id + ":" + (tag ?? "")
        if let hit = cache.object(forKey: key as NSString) { return hit }
        if let existing = requests[key] { return await existing.value }
        // A background must never wait for an entire shelf of posters.
        while requests.keys.filter({ $0.hasPrefix(wide ? "wide:" : "cover:") }).count >= (wide ? 1 : 3) {
            do { try await Task.sleep(for: .milliseconds(40)) } catch { return nil }
            if let hit = cache.object(forKey: key as NSString) { return hit }
            if let existing = requests[key] { return await existing.value }
        }
        guard !Task.isCancelled else { return nil }
        let request = Task { () -> UIImage? in
            let path = "/v1/artwork?id=jellyfin." + id.replacingOccurrences(of: "-", with: "")
            let question = wide ? ["backdrop": ["item": id]] : ["artwork": ["path": path]]
            guard let data = await connection.ask(library: question),
                  let picture = try? JSONDecoder().decode(Picture.self, from: data),
                  let image = UIImage(data: picture.jpeg) else { return nil }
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
    var fallbackID: String?
    var tag: String?
    @State private var image: UIImage?
    @State private var softened = false
    @Environment(\.accessibilityReduceMotion) private var reduced

    var body: some View {
        GeometryReader { bounds in
            if let image {
                Image(uiImage: image).resizable().scaledToFill()
                    .frame(width: bounds.size.width, height: bounds.size.height).clipped()
                    .blur(radius: softened ? 20 : 0)
                    .accessibilityHidden(true)
            }
        }
        .task(id: id + ":" + (tag ?? "")) {
            if wide {
                do { try await Task.sleep(for: .milliseconds(300)) } catch { return }
            } else { image = nil }
            var next = enabled ? await artwork.image(id, wide: wide, tag: tag) : nil
            guard !Task.isCancelled else { return }
            let needsStill = wide && next == nil && enabled
            if needsStill { next = await artwork.image(id, wide: false) }
            if next == nil, let fallbackID, !Task.isCancelled {
                next = await artwork.image(fallbackID, wide: false)
            }
            guard !Task.isCancelled else { return }
            withAnimation(reduced ? nil : .easeOut(duration: 0.22)) {
                softened = needsStill
                image = next
            }
        }
    }
}

extension View {
    /// Extend the background behind the app header and the tvOS overscan margins.
    func tvBackdrop() -> some View {
        overlay(LinearGradient(colors: [.black.opacity(0.7), .clear, .clear, .clear],
                               startPoint: .top, endPoint: .bottom))
            .padding(.horizontal, -180).padding(.top, -300).padding(.bottom, -130)
            .allowsHitTesting(false)
    }
}
