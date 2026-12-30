/// Why a lifecycle command did not succeed. The exit code is the contract consumers script against,
/// and `rust/axon-cli` keeps the same one.
enum CLIError: Error, CustomStringConvertible {
    /// The command was used wrongly.
    case missingArguments(String)
    /// The command was used correctly and could not be completed.
    case operationFailed(String)

    var description: String {
        switch self {
        case let .missingArguments(message), let .operationFailed(message):
            return message
        }
    }

    var exitCode: Int32 {
        switch self {
        case .missingArguments:
            return 2
        case .operationFailed:
            return 1
        }
    }
}
