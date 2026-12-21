#if os(macOS) || os(Linux)
import Foundation
import Testing
@testable import JetlinkServer
#if os(Linux)
import Glibc
#else
import Darwin
#endif

extension N16Tests {
  @Test("NOO v8 requires the Parallax graph, a full stock row and its own map")
  func nooV8Contract() {
    func graph(_ sha: String = NooV8.graph, _ outputs: Int = 22_040) -> ModelSpec {
      ModelSpec(sha256: sha, nbytes: 766236295, frameSkip: 4,
                inputShapes: [NamedShape("new_img", [2, 6, 128, 256]), NamedShape("desire", [8]),
                              NamedShape("traffic_convention", [1, 2]), NamedShape("action_t", [1, 2])],
                outputShapes: [NamedShape("outputs", [1, outputs])],
                outputSlices: [NamedSlice("hidden_state", 2066..<18450)], checkpoint: nil)
    }
    let request: Wire.Flag = [.wantHidden, .nooV8]
    #expect(request.rawValue == 68)
    #expect(NooV8.accepts(request, spec: graph()))
    #expect(NooV8.accepts([request, .framePreloaded, .wantState, .resetQueues], spec: graph()))
    #expect(!NooV8.accepts(.wantHidden, spec: graph()))
    #expect(!NooV8.accepts(.nooV8, spec: graph()))
    #expect(!NooV8.accepts([request, .navMap], spec: graph()))
    #expect(!NooV8.accepts([request, .reuseMap], spec: graph()))
    #expect(!NooV8.accepts(request, spec: graph("other")))
    #expect(!NooV8.accepts(request, spec: graph(NooV8.graph, 18_452)))
    #expect(!NooV8.accepts(request, spec: graph().withFrameSkip(2)))
    #expect(NooV8.packed == 64 * 4 + 65536)
    #expect(NooV8.trt == "10.16.2.10")
    let packed = NooV8.probePacked()
    #expect(packed.count == NooV8.packed / 4)
    #expect(Array(packed[8...12]) == [1, 0, 0.48, 0.375, 6])
    #expect(packed[16] == 1 && packed[27] == 1)
    #expect(packed[17..<64].reduce(0, +) == 1)
    let hasMap = packed.withUnsafeBytes { $0.dropFirst(256).allSatisfy { $0 == 1 } }
    #expect(hasMap)
  }

  @Test("NOO v8 accepts only protected root-owned socket paths")
  func nooV8Ownership() {
    func file(_ kind: FileAttributeType, owner: Int = 0, mode: Int) -> [FileAttributeKey: Any] {
      [.type: kind, .ownerAccountID: NSNumber(value: owner), .posixPermissions: NSNumber(value: mode)]
    }
    let dir = file(.typeDirectory, mode: 0o755)
    let node = file(.typeSocket, mode: 0o660)
    #expect(NooV8.trusted(dir, node))
    #expect(!NooV8.trusted(file(.typeDirectory, mode: 0o775), node))
    #expect(!NooV8.trusted(file(.typeDirectory, owner: 1000, mode: 0o750), node))
    #expect(!NooV8.trusted(dir, file(.typeSocket, owner: 1000, mode: 0o660)))
    #expect(!NooV8.trusted(dir, file(.typeSocket, mode: 0o666)))
    #expect(!NooV8.trusted(dir, file(.typeSymbolicLink, mode: 0o600)))
    let testDir = file(.typeDirectory, owner: 501, mode: 0o700)
    let testNode = file(.typeSocket, owner: 501, mode: 0o600)
    #expect(!NooV8.trusted(testDir, testNode))
    #expect(NooV8.trusted(testDir, testNode, probeUID: 501))
    #expect(!NooV8.trusted(testDir, testNode, probeUID: 502))
    #expect(!NooV8.trusted(file(.typeDirectory, owner: 501, mode: 0o750), testNode, probeUID: 501))
    #expect(!NooV8.trusted(testDir, file(.typeSocket, owner: 501, mode: 0o660), probeUID: 501))
    #expect(!NooV8.trusted(file(.typeDirectory, mode: 0o700), file(.typeSocket, mode: 0o600), probeUID: 0))
  }

  @Test("NOO v8 checks the helper, frame and finite result", .serialized, arguments: ["valid", "wrongGraph", "stale", "nan", "inf", "eof", "partial", "timeout", "expired", "noReset", "diagnostic", "diagnosticExpired"])
  func nooV8Socket(_ scenario: String) throws {
    #if os(Linux)
    let stream = Int32(SOCK_STREAM.rawValue)
    #else
    let stream = SOCK_STREAM
    #endif
    var sockets: [Int32] = [-1, -1]
    let rc = socketpair(AF_UNIX, stream, 0, &sockets)
    try #require(rc == 0)
    let peer = sockets[1]
    let finished = DispatchSemaphore(value: 0)
    let ready = DispatchSemaphore(value: 0)
    Thread.detachNewThread {
      defer { finished.signal() }
      let file = FileHandle(fileDescriptor: peer, closeOnDealloc: true)
      defer { try? file.close() }
      ready.signal()
      guard file.readData(ofLength: 8) == Data("SSNOOV81".utf8) else { return }
      let graph = scenario == "wrongGraph" ? String(repeating: "0", count: 64) : NooV8.graph
      try? file.write(contentsOf: Data(graph.utf8))
      if ["wrongGraph", "expired", "noReset", "diagnosticExpired"].contains(scenario) { return }
      let data = file.readData(ofLength: NooV8.requestSize)
      guard data.count == NooV8.requestSize else { return }
      let valid = data.withUnsafeBytes { (buf: UnsafeRawBufferPointer) -> Bool in
        buf.loadUnaligned(as: UInt32.self) == 42 && buf.loadUnaligned(fromByteOffset: 4, as: UInt32.self) == 69
          && buf[8 + 64 * 4] == 99 && buf[8 + NooV8.packed - 1] == 200
          && buf.loadUnaligned(fromByteOffset: buf.count - 4, as: Float.self) == 3.25
      }
      if !valid || scenario == "eof" { return }
      if scenario == "timeout" { Thread.sleep(forTimeInterval: 0.08); return }
      var row = [Float](repeating: 0.125, count: 166)
      if scenario == "nan" { row[165] = .nan }
      if scenario == "inf" { row[0] = .infinity }
      try? file.write(contentsOf: Data([scenario == "stale" ? 41 : 42, 0, 0, 0]))
      if scenario == "partial" { row.removeLast() }
      try? file.write(contentsOf: row.withUnsafeBytes { Data($0) })
    }
    defer {
      let done = finished.wait(timeout: .now() + 1)
      #expect(done == .success)
    }
    // Start timing only once the fake peer has its own thread.
    ready.wait()
    let connection = NooV8(owning: sockets[0])
    if scenario == "wrongGraph" {
      #expect(connection == nil)
      return
    }
    let helper = try #require(connection)
    var packed = [UInt8](repeating: 0, count: NooV8.packed)
    packed[64 * 4] = 99
    packed[packed.count - 1] = 200
    var output = [Float](repeating: 3.25, count: NooV8.stock + NooV8.lateral)
    let flags: Wire.Flag = scenario == "noReset" ? [.nooV8, .wantHidden] : [.resetQueues, .nooV8, .wantHidden]
    // A 50 ms camera result is rejected in production even when the
    // same synthetic sample is accepted for diagnostic timing.
    let age: UInt64 = scenario == "diagnosticExpired" ? 210_000_000 :
      (["expired", "diagnostic"].contains(scenario) ? 50_000_000 : 0)
    let started = DispatchTime.now().uptimeNanoseconds - age
    let success = packed.withUnsafeBytes { (bytes: UnsafeRawBufferPointer) in
      if scenario.hasPrefix("diagnostic") {
        return helper.synthetic(frame: 42, flags: flags, packed: bytes.baseAddress!, output: &output, started: started)
      }
      return helper.infer(frame: 42, flags: flags, packed: bytes.baseAddress!, output: &output, started: started)
    }
    let expected = scenario == "valid" || scenario == "diagnostic"
    #expect(success == expected)
    #expect(output.prefix(NooV8.stock).allSatisfy { $0 == 3.25 })
    if success {
      #expect(output.suffix(166).allSatisfy { $0 == 0.125 })
    } else {
      #expect(output.suffix(166).allSatisfy { $0.isNaN })
    }
    // Never reuse a successful frame or a failed exchange.
    let retry = packed.withUnsafeBytes {
      helper.infer(frame: 42, flags: [.nooV8, .wantHidden], packed: $0.baseAddress!, output: &output,
                   started: DispatchTime.now().uptimeNanoseconds)
    }
    #expect(!retry)
    #expect(output.suffix(166).allSatisfy { $0.isNaN })
  }
}
#endif
