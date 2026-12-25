import CryptoKit
import Darwin
import Foundation
import Security

/// Only Rust interprets the credential. The address and the credential live
/// together in Keychain, never in settings, history, or the address hint.
struct JellyfinSavedSession: Codable {
    let server: String
    let credential: String

    var valid: Bool {
        guard !credential.isEmpty, let url = URLComponents(string: server) else { return false }
        return url.scheme?.lowercased() == "https" && url.host?.isEmpty == false &&
            url.user == nil && url.password == nil && url.query == nil && url.fragment == nil
    }
}

enum JellyfinStoreError: Error { case locked, denied }

protocol JellyfinSessionStore: AnyObject {
    // Callers and completions run on the main queue.
    func read(_ completion: @escaping (Result<JellyfinSavedSession?, Error>) -> Void)
    func save(_ session: JellyfinSavedSession, completion: @escaping (Bool) -> Void)
    func forget(_ completion: @escaping (Bool) -> Void)
}

/// The local profile holds only a random reference. Invalidate it before
/// asynchronous deletion, so a locked Keychain cannot undo a sign-out on
/// the next launch. A late save is never allowed to republish that reference.
final class JellyfinKeychainStore: JellyfinSessionStore {
    private let reference: URL
    private let profile: String
    private var pending: UUID?
    private let queue = DispatchQueue(label: "OKPlayer.Jellyfin.Keychain", qos: .userInitiated)

    typealias Helper = (Operation, [String: String]) -> Response
    private let helper: Helper

    init(directory: URL, bundleID _: String, helper: @escaping Helper = JellyfinKeychainStore.runHelper) {
        self.helper = helper
        reference = directory.appendingPathComponent("jellyfin-sign-in")
        let digest = SHA256.hash(data: Data(directory.standardizedFileURL.path.utf8))
        profile = digest.map { String(format: "%02x", $0) }.joined()
    }

    private func current() throws -> UUID? {
        let data: Data
        do {
            data = try Data(contentsOf: reference)
        } catch let error as CocoaError where error.code == .fileReadNoSuchFile || error.code == .fileNoSuchFile {
            return nil
        }
        guard data.count == 36, let id = UUID(uuidString: String(decoding: data, as: UTF8.self)) else {
            throw CocoaError(.fileReadCorruptFile)
        }
        return id
    }

    // macOS can deny a different build access to a login Keychain item even
    // when its designated requirement is unchanged. Use a stable, separately
    // signed helper. It derives the bundle identifier from its actual parent.
    enum Operation: String { case read, save, delete }
    enum Response { case success(Data), missing, locked, denied, failed }
    private static let maximumBytes = 32 * 1024

    private static let flags = SecCSFlags(rawValue: 0)
    private static let helperIdentifier = "uk.oklabs.ok-player.jellyfin-keychain"

    private static func leaf(_ code: SecStaticCode, identifier: String? = nil) -> Data? {
        var raw: CFDictionary?
        guard SecCodeCopySigningInformation(code, SecCSFlags(rawValue: kSecCSSigningInformation), &raw) == errSecSuccess,
              let info = raw as? [String: Any],
              let certificates = info[kSecCodeInfoCertificates as String] as? [SecCertificate],
              let certificate = certificates.first else { return nil }
        if let identifier, info[kSecCodeInfoIdentifier as String] as? String != identifier { return nil }
        let der = SecCertificateCopyData(certificate) as Data
        return der.isEmpty ? nil : der
    }

    private static func runningLeaf(_ code: SecCode, identifier: String? = nil) -> Data? {
        var disk: SecStaticCode?
        guard SecCodeCheckValidity(code, flags, nil) == errSecSuccess,
              SecCodeCopyStaticCode(code, flags, &disk) == errSecSuccess, let disk else { return nil }
        return leaf(disk, identifier: identifier)
    }

    private static func trustedSigner(at url: URL) -> Data? {
        var running: SecCode?
        var helper: SecStaticCode?
        guard SecCodeCopySelf(flags, &running) == errSecSuccess, let running,
              let signer = runningLeaf(running),
              SecStaticCodeCreateWithPath(url as CFURL, flags, &helper) == errSecSuccess, let helper,
              SecStaticCodeCheckValidity(helper, flags, nil) == errSecSuccess,
              leaf(helper, identifier: helperIdentifier) == signer else { return nil }
        return signer
    }

    private static func trustedChild(_ process: Process, signer: Data) -> Bool {
        guard process.isRunning else { return false }
        let attributes = [kSecGuestAttributePid as String: NSNumber(value: process.processIdentifier)]
        var child: SecCode?
        guard SecCodeCopyGuestWithAttributes(nil, attributes as CFDictionary, flags, &child) == errSecSuccess,
              let child, runningLeaf(child, identifier: helperIdentifier) == signer else { return false }
        return process.isRunning
    }

    private func invoke(_ operation: Operation, _ id: UUID, data: Data? = nil) -> Response {
        var request = ["operation": operation.rawValue, "profile": profile, "account": id.uuidString]
        if let data {
            guard data.count <= Self.maximumBytes else { return .failed }
            request["data"] = data.base64EncodedString()
        }
        return helper(operation, request)
    }

    private static func runHelper(_ operation: Operation, _ request: [String: String]) -> Response {
        let executable = Bundle.main.bundleURL.appendingPathComponent("Contents/Helpers/okp-jellyfin-keychain")
        guard let signer = Self.trustedSigner(at: executable) else { return .failed }
        let process = Process()
        let input = Pipe.forProcess()
        let output = Pipe.forProcess()
        let writer = input.fileHandleForWriting
        let reader = output.fileHandleForReading
        process.executableURL = executable
        process.environment = [:]
        process.standardInput = input
        process.standardOutput = output
        process.standardError = FileHandle.nullDevice
        // A helper that fails its own parent check can exit before reading.
        // Never let that close the player with SIGPIPE.
        guard fcntl(writer.fileDescriptor, F_SETNOSIGPIPE, 1) != -1 else { return .failed }
        do {
            let payload = try JSONSerialization.data(withJSONObject: request, options: .withoutEscapingSlashes)
            try process.run()
            // Bound both sides of the pipe, including a stalled login Keychain.
            // The helper consumes stdin through EOF before producing a reply.
            let timeout = DispatchWorkItem {
                if process.isRunning { kill(process.processIdentifier, SIGKILL) }
            }
            DispatchQueue.global(qos: .utility).asyncAfter(deadline: .now() + 5, execute: timeout)
            defer { timeout.cancel() }
            // A path can be replaced between signature validation and exec.
            // Authenticate the actual child before sending even the account ID.
            guard Self.trustedChild(process, signer: signer) else { throw CocoaError(.fileReadNoPermission) }
            try writer.write(contentsOf: payload)
            try writer.close()
            var response = Data()
            let limit = operation == .read ? Self.maximumBytes : 0
            while let chunk = try reader.read(upToCount: limit + 1 - response.count), !chunk.isEmpty {
                response.append(chunk)
                guard response.count <= limit else { throw CocoaError(.fileReadTooLarge) }
            }
            process.waitUntilExit()
            guard process.terminationReason == .exit else { return .failed }
            switch process.terminationStatus {
            case 0: return .success(response)
            case 3 where response.isEmpty: return .missing
            case 4 where response.isEmpty: return .locked
            case 5 where response.isEmpty: return .denied
            default: return .failed
            }
        } catch {
            try? writer.close()
            try? reader.close()
            if process.isRunning { kill(process.processIdentifier, SIGKILL) }
            return .failed
        }
    }

    func read(_ completion: @escaping (Result<JellyfinSavedSession?, Error>) -> Void) {
        let id: UUID
        do {
            guard let savedID = try current() else { completion(.success(nil)); return }
            id = savedID
        } catch {
            completion(.failure(error))
            return
        }
        queue.async { [self] in
            let result: Result<JellyfinSavedSession?, Error>
            switch invoke(.read, id) {
            case .missing: result = .success(nil)
            case .success(let data):
                if let saved = try? JSONDecoder().decode(JellyfinSavedSession.self, from: data), saved.valid {
                    result = .success(saved)
                } else {
                    result = .failure(CocoaError(.fileReadCorruptFile))
                }
            case .locked: result = .failure(JellyfinStoreError.locked)
            case .denied: result = .failure(JellyfinStoreError.denied)
            case .failed: result = .failure(CocoaError(.fileReadNoPermission))
            }
            DispatchQueue.main.async {
                guard (try? self.current()) == id else { completion(.success(nil)); return }
                completion(result)
            }
        }
    }

    func save(_ session: JellyfinSavedSession, completion: @escaping (Bool) -> Void) {
        guard session.valid, let data = try? JSONEncoder().encode(session) else { completion(false); return }
        let id = UUID()
        pending = id
        queue.async { [self] in
            let result = invoke(.save, id, data: data)
            DispatchQueue.main.async { [self] in
                guard case .success = result else { completion(false); return }
                guard pending == id else { delete(id, completion: { _ in }); completion(false); return }
                pending = nil
                do {
                    let previous = try current()
                    try FileManager.default.createDirectory(at: reference.deletingLastPathComponent(),
                                                            withIntermediateDirectories: true)
                    try Data(id.uuidString.utf8).write(to: reference, options: .atomic)
                    if let previous { delete(previous, completion: { _ in }) }
                    completion(true)
                } catch {
                    delete(id, completion: { _ in })
                    completion(false)
                }
            }
        }
    }

    func forget(_ completion: @escaping (Bool) -> Void) {
        pending = nil
        do {
            guard let id = try current() else { completion(true); return }
            // If removal fails, still attempt deletion from Keychain.
            try? FileManager.default.removeItem(at: reference)
            delete(id, completion: completion)
        } catch {
            completion(false)
        }
    }

    private func delete(_ id: UUID, completion: @escaping (Bool) -> Void) {
        queue.async { [self] in
            let removed: Bool
            switch invoke(.delete, id) {
            case .success, .missing: removed = true
            case .failed, .locked, .denied: removed = false
            }
            DispatchQueue.main.async { completion(removed) }
        }
    }
}
