#if OKP_REMOTE_SETUP
import Foundation
import RemoteKit

extension AppModel {
    /// Once per launch, and only when its environment asks for it.
    func runSetup() async {
        guard let setup = RemoteSetup(environment: ProcessInfo.processInfo.environment) else { return }
        let files = SetupFiles(directory: URL.cachesDirectory)
        if let address = setup.address {
            guard let player = await RemoteSetup.pair(pairing(address: address), clientName: Self.phoneName, files: files) else { return }
            use(player)
        }
        guard let check = setup.check else { return }
        guard let player = link.player, !link.isOwn, let credential = secrets.credential(for: player.id) else {
            files.report("\(check): no paired player is chosen")
            return
        }
        let (endpoints, phone) = (link.endpoints(for: player), memory.clientID)
        await RemoteSetup.run(check, report: files.report) { command in
            try await PlayerClient.paired(with: player, at: endpoints, credential: credential, phone: phone).command(command)
        }
    }
}
#endif
