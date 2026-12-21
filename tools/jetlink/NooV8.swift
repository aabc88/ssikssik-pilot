import Foundation
#if os(Linux)
import Glibc
#elseif os(macOS)
import Darwin
#endif

/// One optional helper connection per USB session. The stock graph and its
/// complete row remain unchanged; the 166 lateral values travel separately.
final class NooV8 {
  static let key = "ssikssik_noo_v8"
  static let graph = "74830595ed4276e9b897b3a38bb214f93fa58e684e1d1ccd3ee47241813e8be9"
  static let trt = "10.16.2.10"
  static let stock = 22_040
  static let lateral = 166
  static let extra = (1 + 4 + 47) * 4 + 65_536
  static let packed = 12 * 4 + extra
  static let requestSize = 8 + packed + stock * 4
  static let replySize = 4 + lateral * 4

  /// The parked benchmark and the helper's own probe use the same
  /// non-empty route. Running on zeros would skip the curb correction.
  static func probePacked() -> [Float] {
    var inputs = [Float](repeating: 0, count: packed / 4)
    inputs[8...12] = [1, 0, 0.48, 0.375, 6]
    inputs[16] = 1
    inputs[27] = 1
    _ = inputs.withUnsafeMutableBytes { (bytes: UnsafeMutableRawBufferPointer) in
      bytes.baseAddress!.advanced(by: 256).initializeMemory(as: UInt8.self, repeating: 1, count: 65536)
    }
    return inputs
  }

  static func accepts(_ flags: Wire.Flag, spec: ModelSpec) -> Bool {
    flags.contains([.nooV8, .wantHidden])
      && flags.subtracting([.resetQueues, .wantState, .wantHidden, .framePreloaded, .nooV8]).isEmpty
      && spec.sha256 == graph && spec.frameSkip == 4 && spec.packedBytes == 48
      && spec.outputCount == stock && spec.hiddenRange == 2066..<18450
  }

  #if os(Linux) || os(macOS)
  private let fd: Int32
  private var previous: UInt32?
  private var failed = false
  private var request = [UInt8](repeating: 0, count: requestSize)
  private var reply = [UInt8](repeating: 0, count: replySize)

  static func trusted(_ dir: [FileAttributeKey: Any], _ socket: [FileAttributeKey: Any], probeUID: UInt32? = nil) -> Bool {
    guard dir[.type] as? FileAttributeType == .typeDirectory,
          socket[.type] as? FileAttributeType == .typeSocket,
          let owner = dir[.ownerAccountID] as? NSNumber,
          let uid = socket[.ownerAccountID] as? NSNumber, uid == owner,
          let mode = dir[.posixPermissions] as? NSNumber,
          let access = socket[.posixPermissions] as? NSNumber else { return false }
    if let probeUID {
      return probeUID != 0 && owner.uint32Value == probeUID && mode.intValue == 0o700 && access.intValue == 0o600
    }
    return owner.intValue == 0 && mode.intValue & 0o022 == 0 && access.intValue & 0o007 == 0
  }

  // A socket alone is not proof that the installed worker passed the timed
  // camera + helper test. Only the CLI probe can connect before verification.
  static func openVerified() -> NooV8? {
    let marker = "/opt/ssikssik-noo-v8/verified-version"
    guard let attrs = try? FileManager.default.attributesOfItem(atPath: marker),
          attrs[.type] as? FileAttributeType == .typeRegular,
          (attrs[.ownerAccountID] as? NSNumber)?.intValue == 0,
          let mode = attrs[.posixPermissions] as? NSNumber, mode.intValue & 0o022 == 0,
          (try? String(contentsOfFile: marker, encoding: .utf8)) == "1\n" else { return nil }
    return open()
  }

  static func open() -> NooV8? {
    connectLocal("/run/ssikssik-noo-v8/infer.sock", probeUID: nil)
  }

  /// Only the explicit CLI benchmark may use a private test socket.
  /// A malformed override fails closed; the serving path never reads it.
  static func openProbe() -> NooV8? {
    guard let path = ProcessInfo.processInfo.environment["SSIKSSIK_NOO_V8_PROBE_SOCKET"] else { return open() }
    let uid = getuid()
    guard uid != 0, geteuid() == uid, path.hasPrefix("/"),
          URL(fileURLWithPath: path).resolvingSymlinksInPath().path == path else { return nil }
    return connectLocal(path, probeUID: uid)
  }

  private static func connectLocal(_ socketPath: String, probeUID: UInt32?) -> NooV8? {
    var address = sockaddr_un()
    address.sun_family = sa_family_t(AF_UNIX)
    let directory = URL(fileURLWithPath: socketPath).deletingLastPathComponent().path
    let files = FileManager.default
    guard let dir = try? files.attributesOfItem(atPath: directory),
          let node = try? files.attributesOfItem(atPath: socketPath),
          trusted(dir, node, probeUID: probeUID) else { return nil }
    let path = Array(socketPath.utf8) + [0]
    guard path.count <= MemoryLayout.size(ofValue: address.sun_path) else { return nil }
    withUnsafeMutableBytes(of: &address.sun_path) { $0.copyBytes(from: path) }
    #if os(Linux)
    let fd = socket(AF_UNIX, Int32(SOCK_STREAM.rawValue | SOCK_CLOEXEC.rawValue | SOCK_NONBLOCK.rawValue), 0)
    #else
    let fd = socket(AF_UNIX, SOCK_STREAM, 0)
    #endif
    guard fd >= 0 else { return nil }
    let connected = withUnsafePointer(to: &address) {
      $0.withMemoryRebound(to: sockaddr.self, capacity: 1) {
        connect(fd, $0, socklen_t(MemoryLayout<sockaddr_un>.size))
      }
    }
    guard connected == 0 else {
      _ = close(fd)
      return nil
    }
    return NooV8(owning: fd)
  }

  init?(owning fd: Int32) {
    self.fd = fd
    #if os(macOS)
    var on: Int32 = 1
    guard setsockopt(fd, SOL_SOCKET, SO_NOSIGPIPE, &on, socklen_t(MemoryLayout<Int32>.size)) == 0 else { return nil }
    #endif
    let deadline = DispatchTime.now().uptimeNanoseconds + 100_000_000
    var magic = Array("SSNOOV81".utf8)
    var answer = [UInt8](repeating: 0, count: 64)
    guard transfer(&magic, writing: true, until: deadline),
          transfer(&answer, writing: false, until: deadline),
          answer.elementsEqual(Self.graph.utf8) else { return nil }
  }

  deinit { _ = close(fd) }

  /// A single wall-clock deadline spans fragmented writes and reads. Never
  /// block on a stalled helper or let a broken socket terminate the server.
  private func transfer(_ data: inout [UInt8], writing: Bool, until deadline: UInt64) -> Bool {
    let events = Int16(writing ? POLLOUT : POLLIN)
    var pollFD = pollfd(fd: fd, events: events, revents: 0)
    #if os(Linux)
    let options = Int32(MSG_DONTWAIT | MSG_NOSIGNAL)
    #else
    let options = MSG_DONTWAIT
    #endif
    return data.withUnsafeMutableBytes { (buf: UnsafeMutableRawBufferPointer) -> Bool in
      var offset = 0
      while offset < buf.count {
        let now = DispatchTime.now().uptimeNanoseconds
        guard now < deadline else { return false }
        let ptr = buf.baseAddress! + offset
        let n = writing ? send(fd, ptr, buf.count - offset, options) : recv(fd, ptr, buf.count - offset, options)
        if n > 0 { offset += n; continue }
        if n < 0 && errno == EINTR { continue }
        guard n < 0 && (errno == EAGAIN || errno == EWOULDBLOCK) else { return false }
        let ready = poll(&pollFD, 1, Int32((deadline - now + 999_999) / 1_000_000))
        if ready < 0 && errno == EINTR { continue }
        guard ready > 0 && pollFD.revents & events != 0 else { return false }
      }
      return DispatchTime.now().uptimeNanoseconds < deadline
    }
  }
  #else
  private init() {}
  #endif

  /// Caller owns at least stock + lateral floats. A failed exchange poisons
  /// the stream; Session drops it and requires a fresh HELLO before retry.
  func infer(frame: UInt32, flags: Wire.Flag, packed: UnsafeRawPointer,
             output: UnsafeMutablePointer<Float>, started: UInt64) -> Bool {
    let deadline = min(started + 45_000_000, DispatchTime.now().uptimeNanoseconds + 20_000_000)
    return exchange(frame: frame, flags: flags, packed: packed, output: output, deadline: deadline)
  }

  /// Only synthetic samples. Never used for live frames or sent over USB.
  func synthetic(frame: UInt32, flags: Wire.Flag, packed: UnsafeRawPointer,
                 output: UnsafeMutablePointer<Float>, started: UInt64, until: UInt64 = .max) -> Bool {
    exchange(frame: frame, flags: flags, packed: packed, output: output, deadline: min(until, started + 200_000_000))
  }

  private func exchange(frame: UInt32, flags: Wire.Flag, packed: UnsafeRawPointer,
                        output: UnsafeMutablePointer<Float>, deadline: UInt64) -> Bool {
    #if os(Linux) || os(macOS)
    let tail = output + Self.stock
    tail.initialize(repeating: .nan, count: Self.lateral)
    guard !failed else { return false }
    // Any partial packet poisons this connection, even if the helper
    // catches up later. A fresh session must explicitly reset its history.
    failed = true
    if !flags.contains(.resetQueues) {
      guard let previous, (1..<0x8000_0000).contains(frame &- previous) else { return false }
    }
    request.withUnsafeMutableBytes { (buf: UnsafeMutableRawBufferPointer) in
      buf.storeBytes(of: frame.littleEndian, as: UInt32.self)
      buf.storeBytes(of: flags.rawValue.littleEndian, toByteOffset: 4, as: UInt32.self)
      let dest = buf.baseAddress! + 8
      dest.copyMemory(from: packed, byteCount: Self.packed)
      (dest + Self.packed).copyMemory(from: output, byteCount: Self.stock * 4)
    }
    guard transfer(&request, writing: true, until: deadline),
          transfer(&reply, writing: false, until: deadline) else { return false }
    let valid = reply.withUnsafeBytes { (buf: UnsafeRawBufferPointer) -> Bool in
      guard buf.loadUnaligned(as: UInt32.self) == frame.littleEndian else { return false }
      for i in 0..<Self.lateral {
        guard buf.loadUnaligned(fromByteOffset: 4 + i * 4, as: Float.self).isFinite else { return false }
      }
      guard DispatchTime.now().uptimeNanoseconds < deadline else { return false }
      UnsafeMutableRawPointer(tail).copyMemory(from: buf.baseAddress! + 4, byteCount: Self.lateral * 4)
      return true
    }
    if valid {
      previous = frame
      failed = false
    }
    return valid
    #else
    return false
    #endif
  }
}
