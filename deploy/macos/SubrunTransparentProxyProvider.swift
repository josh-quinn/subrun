import Darwin
import Foundation
import Network
import NetworkExtension

/// Native macOS Tier 5 transparent redirector System Extension (`INTC-01`).
///
/// Intercepts ONLY outbound TCP/443 flows targeting `subrun`'s three allowlisted AI API hosts
/// (`api.openai.com`, `api.anthropic.com`, `generativelanguage.googleapis.com`) — or their
/// resolved allowlisted public IPs — and forwards raw TLS streams to
/// `subrun serve --transparent-bind 127.0.0.1:8443`.
///
/// All other flows (including loopback and flows originating from the excluded `subrun` UID)
/// return `false` from `handleNewFlow(_:)`, letting macOS route them directly without proxy
/// overhead or self-interception loops.
///
/// Deployment prerequisites (see `deploy/macos/MACOS_TIER5.md`):
/// - Apple Developer Program signing identity (`Developer ID Application`)
/// - Entitlement: `com.apple.developer.networking.networkextension` = `["app-proxy-provider-systemextension"]`
/// - Notarized macOS host container app + user approval in Privacy & Security
final class SubrunTransparentProxyProvider: NETransparentProxyProvider {
    private static let allowlistedHosts: Set<String> = [
        "api.openai.com",
        "api.anthropic.com",
        "generativelanguage.googleapis.com",
    ]

    private let transparentHost = NWEndpoint.Host("127.0.0.1")
    private var transparentPort = NWEndpoint.Port(integerLiteral: 8443)
    private var excludedUid: uid_t?
    private var allowlistedIps: Set<String> = []
    private let queue = DispatchQueue(label: "com.subrun.transparent-proxy", qos: .userInitiated)

    override func startProxy(
        options: [String: Any]? = nil,
        completionHandler: @escaping (Error?) -> Void
    ) {
        if let portValue = options?["transparentPort"] as? UInt16,
           let nwPort = NWEndpoint.Port(rawValue: portValue) {
            transparentPort = nwPort
        }
        if let uidValue = options?["excludedUid"] as? UInt32 {
            excludedUid = uid_t(uidValue)
        } else if let uidNumber = options?["excludedUid"] as? NSNumber {
            excludedUid = uid_t(uidNumber.uint32Value)
        }
        if let ips = options?["allowlistedIps"] as? [String] {
            allowlistedIps = Set(ips.map { $0.trimmingCharacters(in: .whitespacesAndNewlines).lowercased() })
        }

        let settings = NETransparentProxyNetworkSettings(tunnelRemoteAddress: "127.0.0.1")
        let ipv4Port443Rule = NENetworkRule(
            remoteNetwork: NWHostEndpoint(hostname: "0.0.0.0", port: "443"),
            remotePrefix: 0,
            localNetwork: nil,
            localPrefix: 0,
            protocol: .TCP,
            direction: .outbound
        )
        let ipv6Port443Rule = NENetworkRule(
            remoteNetwork: NWHostEndpoint(hostname: "::", port: "443"),
            remotePrefix: 0,
            localNetwork: nil,
            localPrefix: 0,
            protocol: .TCP,
            direction: .outbound
        )
        let loopbackV4Rule = NENetworkRule(
            remoteNetwork: NWHostEndpoint(hostname: "127.0.0.0", port: "0"),
            remotePrefix: 8,
            localNetwork: nil,
            localPrefix: 0,
            protocol: .any,
            direction: .outbound
        )
        let loopbackV6Rule = NENetworkRule(
            remoteNetwork: NWHostEndpoint(hostname: "::1", port: "0"),
            remotePrefix: 128,
            localNetwork: nil,
            localPrefix: 0,
            protocol: .any,
            direction: .outbound
        )
        settings.includedNetworkRules = [ipv4Port443Rule, ipv6Port443Rule]
        settings.excludedNetworkRules = [loopbackV4Rule, loopbackV6Rule]

        setTunnelNetworkSettings(settings) { error in
            completionHandler(error)
        }
    }

    override func stopProxy(
        with reason: NEProviderStopReason,
        completionHandler: @escaping () -> Void
    ) {
        completionHandler()
    }

    private func sourceEffectiveUid(of flow: NEAppProxyFlow) -> uid_t? {
        guard let tokenData = flow.metaData.sourceAppAuditToken,
              tokenData.count == MemoryLayout<audit_token_t>.size else {
            return nil
        }
        return tokenData.withUnsafeBytes { rawBuffer in
            let token = rawBuffer.load(as: audit_token_t.self)
            return audit_token_to_euid(token)
        }
    }

    override func handleNewFlow(_ flow: NEAppProxyFlow) -> Bool {
        guard let tcpFlow = flow as? NEAppProxyTCPFlow,
              let endpoint = tcpFlow.remoteEndpoint as? NWHostEndpoint,
              endpoint.port == "443" else {
            return false
        }

        if let excludedUid,
           let sourceUid = sourceEffectiveUid(of: flow),
           sourceUid == excludedUid {
            // Decline flows from the subrun proxy UID to prevent self-interception loops.
            return false
        }

        let normalizedHost = endpoint.hostname
            .trimmingCharacters(in: .whitespacesAndNewlines)
            .lowercased()
            .trimmingCharacters(in: CharacterSet(charactersIn: "."))

        guard Self.allowlistedHosts.contains(normalizedHost)
                || allowlistedIps.contains(normalizedHost) else {
            // Non-AI host: decline interception so macOS delivers the flow untouched.
            return false
        }

        let upstream = NWConnection(
            host: transparentHost,
            port: transparentPort,
            using: .tcp
        )

        tcpFlow.open(withLocalEndpoint: nil) { [weak self] openError in
            guard let self else {
                upstream.cancel()
                return
            }
            if let openError {
                tcpFlow.closeReadWithError(openError)
                tcpFlow.closeWriteWithError(openError)
                upstream.cancel()
                return
            }

            upstream.stateUpdateHandler = { state in
                switch state {
                case .ready:
                    self.pumpFlowToUpstream(tcpFlow: tcpFlow, upstream: upstream)
                    self.pumpUpstreamToFlow(tcpFlow: tcpFlow, upstream: upstream)
                case .failed(let err):
                    tcpFlow.closeReadWithError(err)
                    tcpFlow.closeWriteWithError(err)
                case .cancelled:
                    tcpFlow.closeReadWithError(nil)
                    tcpFlow.closeWriteWithError(nil)
                default:
                    break
                }
            }
            upstream.start(queue: self.queue)
        }

        return true
    }

    private func pumpFlowToUpstream(tcpFlow: NEAppProxyTCPFlow, upstream: NWConnection) {
        tcpFlow.readData { [weak self] data, error in
            if let error {
                upstream.cancel()
                tcpFlow.closeReadWithError(error)
                return
            }
            guard let data, !data.isEmpty else {
                upstream.send(
                    content: nil,
                    contentContext: .finalMessage,
                    isComplete: true,
                    completion: .contentProcessed { _ in }
                )
                return
            }
            upstream.send(content: data, completion: .contentProcessed { sendErr in
                if let sendErr {
                    tcpFlow.closeWriteWithError(sendErr)
                    upstream.cancel()
                    return
                }
                self?.pumpFlowToUpstream(tcpFlow: tcpFlow, upstream: upstream)
            })
        }
    }

    private func pumpUpstreamToFlow(tcpFlow: NEAppProxyTCPFlow, upstream: NWConnection) {
        upstream.receive(minimumIncompleteLength: 1, maximumLength: 65_536) {
            [weak self] data, _, isComplete, error in
            if let error {
                tcpFlow.closeWriteWithError(error)
                upstream.cancel()
                return
            }
            if let data, !data.isEmpty {
                tcpFlow.write(data) { writeErr in
                    if let writeErr {
                        upstream.cancel()
                        tcpFlow.closeReadWithError(writeErr)
                        return
                    }
                    if isComplete {
                        tcpFlow.closeWriteWithError(nil)
                    } else {
                        self?.pumpUpstreamToFlow(tcpFlow: tcpFlow, upstream: upstream)
                    }
                }
            } else if isComplete {
                tcpFlow.closeWriteWithError(nil)
            }
        }
    }
}
