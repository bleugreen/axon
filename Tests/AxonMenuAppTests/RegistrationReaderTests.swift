@testable import AxonMenuApp
import Foundation
import Testing

private let bundle = URL(fileURLWithPath: "/Users/axon/.local/lib/axon/0.4.1/Axon.app")

@Test func theRegisteredPathIsReadFromTheStatusDocument() throws {
    let registered = #"{"daemon":{"running":true},"registration":{"jobs":[],"mechanism":"launchd","path":"/A/Axon","registered":true}}"#
    #expect(try RegistrationReader.registeredPath(in: Data(registered.utf8)) == "/A/Axon")
    let absent = #"{"registration":{"mechanism":"launchd","reason":"not-registered","registered":false}}"#
    #expect(try RegistrationReader.registeredPath(in: Data(absent.utf8)) == nil)
    #expect(throws: DecodingError.self) {
        try RegistrationReader.registeredPath(in: Data(#"{"schemaVersion":"health-v2"}"#.utf8))
    }
}

@Test func onlyALoginItemOutsideThisBundleIsWorthAWarning() {
    func warning(_ path: String?) -> String? {
        RegistrationReader.warning(registeredPath: path, enclosingBundle: bundle)
    }
    #expect(warning(nil) == nil)
    #expect(warning(bundle.path + "/Contents/MacOS/Axon") == nil)
    #expect(warning("/Applications/Axon.app/Contents/MacOS/Axon")
        == "Login item points at /Applications/Axon.app/Contents/MacOS/Axon")
    // A sibling whose name starts the same way is another bundle.
    #expect(warning(bundle.path + ".old/Contents/MacOS/Axon") != nil)
}

@Test func aCLIThatFailsOrIsMissingIsAnErrorRatherThanAnAnswer() throws {
    #expect(throws: RegistrationReader.CommandFailed.self) {
        try RegistrationReader.registeredPath(askedOf: URL(fileURLWithPath: "/usr/bin/false"))
    }
    #expect(throws: (any Error).self) {
        try RegistrationReader.registeredPath(askedOf: bundle.appendingPathComponent("missing"))
    }
}
