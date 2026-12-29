@testable import AxonMenuApp
import Testing

@MainActor
@Suite("UpdateRoute")
struct UpdateRouteTests {
    /// Answers each resolution in turn and records every route put to the user.
    private func run(
        resolving routes: [UpdateRoute],
        answering answers: [Bool]
    ) async -> (route: UpdateRoute?, asked: [UpdateRoute]) {
        var routes = routes
        var answers = answers
        var asked: [UpdateRoute] = []
        let route = await UpdateRoute.confirmed(
            resolve: { routes.removeFirst() },
            confirm: { asked.append($0); return answers.removeFirst() }
        )
        #expect(routes.isEmpty && answers.isEmpty, "every scripted step is used")
        return (route, asked)
    }

    @Test(arguments: [UpdateRoute.homebrew, .direct])
    func anUnchangedRouteRunsAfterOneConfirmation(route: UpdateRoute) async {
        let result = await run(resolving: [route, route], answering: [true])
        #expect(result.route == route)
        #expect(result.asked == [route])
    }

    @Test(arguments: [(UpdateRoute.homebrew, UpdateRoute.direct), (.direct, .homebrew)])
    func aRouteThatChangesAfterConfirmationIsConfirmedAgain(before: UpdateRoute, after: UpdateRoute) async {
        let result = await run(resolving: [before, after, after], answering: [true, true])
        #expect(result.route == after)
        #expect(result.asked == [before, after])
    }

    @Test func decliningTheChangedRouteRunsNothing() async {
        let result = await run(resolving: [.homebrew, .direct], answering: [true, false])
        #expect(result.route == nil)
        #expect(result.asked == [.homebrew, .direct])
    }

    @Test func decliningRunsNothing() async {
        let result = await run(resolving: [.direct], answering: [false])
        #expect(result.route == nil)
    }
}
