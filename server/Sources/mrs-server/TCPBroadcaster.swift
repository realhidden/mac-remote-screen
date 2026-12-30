import Foundation
import Network

/// TCP server that accepts multiple clients and broadcasts frames to all.
final class TCPBroadcaster: NSObject {
    private let port: UInt16
    private var listener: NWListener?
    private var connections: [NWConnection] = []
    private let connectionsLock = NSLock()
    private var handshake: [UInt8] = []
    /// Most recent keyframe. A client that connects mid-stream cannot decode
    /// anything until a keyframe arrives, and the encoder only emits one per
    /// MaxKeyFrameInterval -- so a static screen could leave a fresh client
    /// waiting a full second, or forever if the encoder is idle. Caching it
    /// means a new client is decodable immediately.
    private var lastKeyframe: [UInt8]?
    private var _clientCount: Int = 0

    /// Number of connected clients. Read by the stats timer on another queue, so
    /// it is computed under the lock rather than stored bare.
    var clientCount: Int {
        connectionsLock.lock()
        defer { connectionsLock.unlock() }
        return _clientCount
    }

    private func setClientCount(_ count: Int) {
        connectionsLock.lock()
        let previous = _clientCount
        _clientCount = count
        connectionsLock.unlock()
        if previous != count {
            print("[tcp] clients: \(count)")
            onClientCountChanged?(count)
        }
    }

    /// Fired when the connected-client count changes, including down to zero.
    ///
    /// The server uses this to stop capturing and encoding entirely while
    /// nobody is watching. `clientCount` alone cannot drive that: it is a
    /// property to poll, and a poll has to run on a timer, which is exactly
    /// the thing being avoided. The transition matters rather than the level,
    /// so a change-only callback is both cheaper and harder to get wrong than
    /// edge-detecting a polled value.
    var onClientCountChanged: ((Int) -> Void)?

    init(port: UInt16) {
        self.port = port
        super.init()
    }

    func start() throws {
        let params = NWParameters.tcp
        let listenPort = NWEndpoint.Port(rawValue: port)!
        // Bind IPv4 explicitly. NetBSD clients and QEMU's 10.0.2.2 host
        // gateway may be IPv4-only; an implicit Network.framework listener
        // otherwise appears as an IPv6 socket on macOS.
        params.requiredLocalEndpoint = .hostPort(host: "0.0.0.0", port: listenPort)
        listener = try NWListener(using: params)
        listener?.stateUpdateHandler = { [weak self] state in
            switch state {
            case .ready:
                print("[tcp] listening on :\(self?.port ?? 0)")
            case .failed(let err):
                print("[tcp] listener failed: \(err)")
            default:
                break
            }
        }
        listener?.newConnectionHandler = { [weak self] connection in
            self?.handleNewConnection(connection)
        }
        listener?.start(queue: DispatchQueue(label: "mrs.server.tcp"))
    }

    private func handleNewConnection(_ connection: NWConnection) {
        connection.start(queue: DispatchQueue(label: "mrs.server.conn"))

        // Handshake first, then a keyframe so the client has something to
        // decode without waiting for the next capture tick. Only then does it
        // join the list: a frame broadcast in between would go out first.
        connectionsLock.lock()
        var preamble = Data(handshake)
        if let kf = lastKeyframe, !kf.isEmpty {
            preamble.append(contentsOf: kf)
            print("[tcp] sent cached keyframe (\(kf.count) bytes) on connect")
        }
        connection.send(content: preamble, completion: .contentProcessed { error in
            if let error { print("[tcp] handshake send error: \(error)") }
        })
        connections.append(connection)
        let total = connections.count
        connectionsLock.unlock()
        setClientCount(total)
        print("[tcp] client connected (\(total) total)")

        // Start reading. Until this existed the connection was write-only: the
        // server sent frames and never called receive, so a client had no way
        // to say anything. Every consumer of a return channel - adaptive
        // quality, an input event, an FPS report - has been blocked on this one
        // line. Anything the client sends that is not a control record is
        // logged and dropped rather than acted on.
        let conn = connection
        receiveClientState(on: conn)
    }

    // MARK: - client -> server

    /// Set by a control record arriving from a client.
    ///
    /// Declared as a callback rather than a protocol type so the broadcaster
    /// does not have to know who is listening, and so a caller can attach
    /// after the first client has already connected.
    var onClientMessage: ((ClientMessage) -> Void)?

    typealias ClientMessage = MRSServerPayload.ClientMessage

    private var receiveBuffers: [ObjectIdentifier: [UInt8]] = [:]
    private let receiveLock = NSLock()

    /// Read control records from one connection until it closes.
    private func receiveClientState(on connection: NWConnection) {
        let key = ObjectIdentifier(connection)

        func loop() {
            connection.receive(minimumIncompleteLength: 1, maximumLength: 64 * 1024) {
                [weak self] data, _, isComplete, error in
                guard let self else { return }

                if let data, !data.isEmpty {
                    self.receiveLock.lock()
                    self.receiveBuffers[key, default: []].append(contentsOf: data)
                    var buffer = self.receiveBuffers[key] ?? []
                    self.receiveLock.unlock()
                    buffer = self.drainControlRecords(from: buffer, key: key)
                    self.receiveLock.lock()
                    self.receiveBuffers[key] = buffer
                    self.receiveLock.unlock()
                }

                if let error {
                    Swift.print("[tcp] receive error: \(error)")
                }
                if isComplete {
                    self.removeReceiveBuffer(key)
                    return
                }
                loop()
            }
        }
        loop()
    }

    /// Pull whole control records out of `buffer`, leaving any partial tail.
    private func drainControlRecords(from buffer: [UInt8],
                                     key: ObjectIdentifier) -> [UInt8] {
        var buffer = buffer
        var index = 0

        while index + Wire.frameHeaderLen <= buffer.count {
            let magic = buffer[index]
            // Only control records are understood from a client today. A frame
            // magic in this direction means a client is sending video at us,
            // which is not a thing it should do; stop and say so rather than
            // trying to interpret it.
            if magic == AudioWire.magic {
                let length = Int(buffer[index + 6]) << 24 | Int(buffer[index + 7]) << 16
                           | Int(buffer[index + 8]) << 8 | Int(buffer[index + 9])
                guard length <= AudioWire.maxPayload else { return [] }
                let total = Wire.frameHeaderLen + length
                guard index + total <= buffer.count else { break }
                let pcm = Array(buffer[(index + Wire.frameHeaderLen)..<(index + total)])
                index += total
                onClientMessage?(.mic(pcm))
                continue
            }
            guard magic == Wire.controlMagic else {
                if magic == Wire.frameMagic {
                    print("[tcp] client sent a frame record, which is not "
                          + "expected; ignoring the rest of this buffer")
                }
                return []
            }

            let flags = buffer[index + 1]
            let length = Int(buffer[index + 6]) << 24 | Int(buffer[index + 7]) << 16
                       | Int(buffer[index + 8]) << 8 | Int(buffer[index + 9])
            guard length <= 4096 else {
                print("[tcp] implausible control length \(length); dropping")
                return []
            }
            let total = Wire.frameHeaderLen + length
            guard index + total <= buffer.count else { break }  // partial; wait

            let payload = Array(buffer[(index + Wire.frameHeaderLen)..<(index + total)])
            index += total
            handle(controlFlags: flags, payload: payload)
        }

        return Array(buffer[index...])
    }

    private func handle(controlFlags flags: UInt8, payload: [UInt8]) {
        let message = ClientMessage.decode(flags: flags, payload: payload)
        if let sink = onClientMessage {
            sink(message)
        } else {
            // Nobody is listening yet. Say so, once per message: a parsed
            // record that goes nowhere silently is indistinguishable from a
            // record that was never parsed, which is exactly the confusion
            // this channel existed to end.
            switch message {
            case .keepalive, .frameAck, .slow, .sound:
                break  // expected traffic; no need to log every second
            case .clientFPS(let fps):
                print("[tcp] client reports \(String(format: "%.1f", fps)) fps "
                      + "(no consumer attached yet)")
            case .brightness(let level):
                print("[tcp] client set brightness to \(level) "
                      + "(no consumer attached yet)")
            case .input, .mic:
                break
            case .unhandled(let flags):
                print("[tcp] unhandled control record, flags 0x\(String(flags, radix: 16))")
            }
        }
    }

    private func removeReceiveBuffer(_ key: ObjectIdentifier) {
        receiveLock.lock()
        receiveBuffers[key] = nil
        receiveLock.unlock()
    }

    /// Remember a keyframe so the next client to connect gets one immediately.
    func noteKeyframe(_ frame: [UInt8]) {
        connectionsLock.lock()
        lastKeyframe = frame
        connectionsLock.unlock()
    }

    /// Re-send the cached keyframe to everyone. Used as a keepalive: H.264
    /// emits nothing when the screen is static, and a client that sees a dead
    /// socket assumes the server vanished.
    func resendKeyframe() -> Bool {
        connectionsLock.lock()
        let kf = lastKeyframe
        let conns = connections
        connectionsLock.unlock()
        guard let kf = kf, !kf.isEmpty, !conns.isEmpty else { return false }
        let d = Data(kf)
        for conn in conns {
            conn.send(content: d, completion: .contentProcessed { _ in })
        }
        return true
    }

    /// Broadcast a frame to all connected clients.
    func broadcast(_ data: [UInt8]) {
        connectionsLock.lock()
        let conns = connections
        connectionsLock.unlock()

        guard !conns.isEmpty else { return }
        let d = Data(data)
        for conn in conns {
            conn.send(content: d, completion: .contentProcessed { [weak self] error in
                if let error {
                    print("[tcp] send error: \(error), disconnecting client")
                    self?.removeConnection(conn)
                }
            })
        }
    }

    private func removeConnection(_ conn: NWConnection) {
        connectionsLock.lock()
        connections.removeAll { $0 === conn }
        let total = connections.count
        connectionsLock.unlock()
        setClientCount(total)
        conn.cancel()
    }

    /// Set the handshake preamble (sent to each new client on connect).
    func setHandshake(_ hs: [UInt8]) {
        connectionsLock.lock()
        handshake = hs
        connectionsLock.unlock()
    }

    /// Liveness ping for a screen that has not changed.
    ///
    /// This used to re-send the cached keyframe every couple of seconds, which
    /// kept the connection warm but spent a whole keyframe on every tick - the
    /// dominant cost of streaming a static desktop. Ten bytes says the same
    /// thing. Clients already ignore control records they do not understand and
    /// keep showing their last decoded frame, so nothing else has to change.
    func sendUnchanged() {
        broadcast(encodeControl(flags: Wire.flagUnchanged, tsMs: 0))
    }

    /// Tell every client the stream is ending on purpose, then close.
    ///
    /// Cancelling outright looks like a network failure to the client: it sits
    /// on a dead socket until its read timeout expires and reports a broken
    /// connection, which is indistinguishable from the Mac falling over. The
    /// end-of-stream control record is already reserved in the protocol for
    /// this and had never been sent by either side.
    ///
    /// The connections are only cancelled once every send has flushed, so the
    /// record cannot be lost to a close that beats the write.
    func endStreamAndStop() {
        listener?.cancel()
        listener = nil

        connectionsLock.lock()
        let conns = connections
        connections.removeAll()
        _clientCount = 0
        connectionsLock.unlock()
        setClientCount(0)

        guard !conns.isEmpty else { return }
        let record = Data(encodeControl(flags: Wire.flagEndOfStream, tsMs: 0))
        let group = DispatchGroup()
        for conn in conns {
            group.enter()
            conn.send(content: record, completion: .contentProcessed { error in
                if let error {
                    print("[tcp] end-of-stream send failed: \(error)")
                }
                conn.cancel()
                group.leave()
            })
        }
        // Wait for the record to actually leave. NWConnection sends
        // asynchronously, and stop() is immediately followed by process exit
        // on SIGINT, so without this the socket is torn down before the 10
        // bytes are handed to the kernel and the client just sees a reset.
        // Bounded, so a wedged peer cannot hold shutdown open.
        _ = group.wait(timeout: .now() + 0.5)
        print("[tcp] sent end-of-stream to \(conns.count) client(s)")
    }

    /// Abrupt teardown, for paths that must not wait on a write (deinit, a
    /// failed start). Callers that can afford to be polite use
    /// `endStreamAndStop()`.
    func stop() {
        listener?.cancel()
        listener = nil
        connectionsLock.lock()
        for c in connections { c.cancel() }
        connections.removeAll()
        _clientCount = 0
        connectionsLock.unlock()
    }
}
