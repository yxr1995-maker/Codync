import Foundation
import Testing
@testable import CodyncKit

@Test func stopRoutesByTheSurfaceTheUserIsReading() {
    #expect(stopTarget(.readOnly) == .none)
    #expect(stopTarget(.group(botId: "g")) == .bot("g"))
    #expect(stopTarget(.chat(botId: "b")) == .bot("b"))
    #expect(stopTarget(.agent(botId: "b")) == .bot("b"))
    #expect(stopTarget(.work(botId: "b", taskId: "t")) == .work(botId: "b", taskId: "t"))
}

@Test func aSubagentContinuationStopsItsAgentOrNamedTask() {
    #expect(stopTarget(.subagent(botId: "b", taskId: nil)) == .bot("b"))
    #expect(stopTarget(.subagent(botId: "b", taskId: "t")) == .work(botId: "b", taskId: "t"))
}
