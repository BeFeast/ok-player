import AppKit

/// What a build made outside main holds. The build script stamps it; a published build has none.
struct TestBuild {
    let base: String
    let repairs: [String]

    var summary: String { ([base] + repairs).joined(separator: " + ") }

    init?(bundle: Bundle = .main) {
        guard let base = bundle.object(forInfoDictionaryKey: "OKPTestBase") as? String else { return nil }
        self.base = base
        repairs = bundle.object(forInfoDictionaryKey: "OKPTestRepairs") as? [String] ?? []
    }
}

/// The "Test build" tag over what the build is made of.
final class TestBuildMark: NSStackView {
    init(_ build: TestBuild, centered: Bool) {
        super.init(frame: .zero)
        let title = NSTextField(labelWithString: "Test build")
        title.font = .systemFont(ofSize: 11, weight: .semibold)
        title.textColor = .labelColor
        title.translatesAutoresizingMaskIntoConstraints = false
        let tag = PalettePanel(fill: .systemOrange.withAlphaComponent(0.14),
                               border: .systemOrange.withAlphaComponent(0.45), radius: 9)
        tag.addSubview(title)
        NSLayoutConstraint.activate([
            title.leadingAnchor.constraint(equalTo: tag.leadingAnchor, constant: 8),
            title.trailingAnchor.constraint(equalTo: tag.trailingAnchor, constant: -8),
            title.topAnchor.constraint(equalTo: tag.topAnchor, constant: 2),
            title.bottomAnchor.constraint(equalTo: tag.bottomAnchor, constant: -2),
        ])
        let contents = NSTextField(wrappingLabelWithString: build.summary)
        contents.font = .systemFont(ofSize: 12)
        contents.textColor = .secondaryLabelColor
        contents.alignment = centered ? .center : .natural
        contents.setContentCompressionResistancePriority(.defaultLow, for: .horizontal)
        contents.setContentCompressionResistancePriority(.required, for: .vertical)
        orientation = .vertical
        alignment = centered ? .centerX : .leading
        spacing = 5
        setViews([tag, contents], in: .top)
    }

    required init?(coder: NSCoder) { fatalError("Use init(_:centered:)") }
}
