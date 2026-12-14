import NetworkExtension

final class PacketTunnelProvider: NEPacketTunnelProvider {
    override func startTunnel(
        options: [String: NSObject]?,
        completionHandler: @escaping @Sendable (Error?) -> Void
    ) {
        // NEPacketTunnelFlow.writePackets injects inbound IP packets. It cannot
        // forward outbound packets. Do not take over routes or DNS without a
        // real transport. See Apple TN3120.
        completionHandler(
            NSError(
                domain: "com.postgate.ios.vpn", code: 1,
                userInfo: [NSLocalizedDescriptionKey: "Device-wide capture is unavailable in this build."]
            ))
    }

    override func stopTunnel(with reason: NEProviderStopReason, completionHandler: @escaping () -> Void) {
        completionHandler()
    }
}
