#if os(Linux) || os(macOS)
  import Foundation
  import Testing
  @testable import JetlinkServer

  struct JetsonAddressesTests {
    @Test func interfaces() {
      #expect(JetsonAddresses.usable("wlan0", "192.168.1.2"))
      #expect(JetsonAddresses.usable("enP8p1s0", "10.0.0.2"))
      for name in ["lo", "docker0", "usb0", "tailscale0", "tun0"] {
        #expect(!JetsonAddresses.usable(name, "10.0.0.2"))
      }
      for ip in ["0.0.0.0", "127.0.0.1", "169.254.2.3", "224.0.0.1", "255.255.255.255", "::1", ""] {
        #expect(!JetsonAddresses.usable("eth0", ip))
      }
    }

    @Test func disconnect() {
      var sample = JetsonAddresses()
      #expect(sample.read(at: 0) { ["10.0.0.1"] } == ["10.0.0.1"])
      #expect(sample.read(at: 0.5) { [] } == ["10.0.0.1"])
      #expect(sample.read(at: 1) { [] }.isEmpty)
    }

    @Test func optInOnly() throws {
      let sampler = TelemetrySampler { ["temp_c": 55.5] }
      defer { sampler.close() }
      for _ in 0..<200 where sampler.read().isEmpty { Thread.sleep(forTimeInterval: 0.005) }
      let normal = try JSONSerialization.jsonObject(with: sampler.json()) as? [String: Any]
      let usb = try JSONSerialization.jsonObject(with: sampler.json(includeIP: true)) as? [String: Any]
      let parked = sampler.read(includeIP: true)
      #expect(parked["addresses"] is [String])
      #expect(parked["temp_c"] as? Double == 55.5)
      #expect(sampler.read(includeIP: false)["addresses"] == nil)
      #expect(sampler.read()["addresses"] == nil)
      #expect(normal?["addresses"] == nil)
      #expect(usb?["addresses"] is [String])
      #expect(usb?["temp_c"] as? Double == 55.5)
      sampler.close()
      #expect(sampler.read(includeIP: true).isEmpty)
    }
  }
#endif
