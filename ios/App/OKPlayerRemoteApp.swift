import AVKit
import RemoteKit
import SwiftUI
import UIKit

@main
struct OKPlayerRemoteApp: App {
    @UIApplicationDelegateAdaptor(Turning.self) private var turning
    @State private var model = AppModel()
    @Environment(\.scenePhase) private var scenePhase

    var body: some Scene {
        WindowGroup {
            RootView()
                .environment(model)
                .onOpenURL { model.tvLaunch.receive($0) }
                .tint(Color(.link))
                #if OKP_REMOTE_SETUP
                .task { await model.runSetup() }
                #endif
                .onChange(of: scenePhase, initial: true) { _, phase in
                    switch phase {
                    case .active: model.enterForeground()
                    case .background: model.enterBackground()
                    default: break
                    }
                }
        }
    }
}

/// The screens of the app stand upright. Only the video turns with the phone.
final class Turning: NSObject, UIApplicationDelegate {
    func application(_ application: UIApplication, supportedInterfaceOrientationsFor window: UIWindow?) -> UIInterfaceOrientationMask {
        var top = window?.rootViewController
        while let next = top?.presentedViewController, !next.isBeingDismissed { top = next }
        return top is AVPlayerViewController ? .allButUpsideDown : .portrait
    }
}
