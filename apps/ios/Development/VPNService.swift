import Foundation

/// Device capture requires an actual tunnel endpoint. Never install a profile
/// or change system routing for Replay or imported captures.
enum VPNService {
    static let status = "Unavailable"
    static let explanation =
        "This build records Replay requests and imported HAR files. It doesn’t route traffic from other apps or decrypt their HTTPS connections."
}
