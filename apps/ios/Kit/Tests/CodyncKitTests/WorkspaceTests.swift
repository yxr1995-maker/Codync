import Foundation
import Testing
@testable import CodyncKit

@Test func ownFolderDraftDoesNotReuseAnotherBotsDirectory() throws {
    let bot = try JSONDecoder().decode(Bot.self, from: Data(#"{"id":"one","name":"One","cwd":"/data/bots/one/workspace","managedWorkspace":true}"#.utf8))
    let draft = BotDraft(bot)
    #expect(draft.cwd.isEmpty)
    #expect(bot.folderName == L10n.tr("Own folder"))
    let encoded = try JSONEncoder().encode(draft)
    let object = try #require(JSONSerialization.jsonObject(with: encoded) as? [String: Any])
    #expect(object["cwd"] as? String == "")
}

@Test func existingProjectFolderRemainsExplicit() throws {
    let bot = try JSONDecoder().decode(Bot.self, from: Data(#"{"id":"one","name":"One","cwd":"/projects/app"}"#.utf8))
    #expect(!bot.managedWorkspace)
    #expect(BotDraft(bot).cwd == "/projects/app")
}

@Test func groupDraftEncodesBoundAndClearedProjects() throws {
    let group = try JSONDecoder().decode(
        Bot.self,
        from: Data(#"{"id":"g1","kind":"group","name":"Crew","members":["a","b"],"projects":["/repo/app"],"projectGitRepos":[true]}"#.utf8)
    )
    #expect(group.isGroup)
    #expect(group.projects == ["/repo/app"])
    #expect(group.isGitProject("/repo/app"))
    #expect(!group.isGitProject("/repo/other"))

    let omitted = try JSONEncoder().encode(GroupDraft(name: "Crew", members: ["a"]))
    let omittedObj = try #require(JSONSerialization.jsonObject(with: omitted) as? [String: Any])
    #expect(omittedObj["projects"] == nil)

    let bound = try JSONEncoder().encode(GroupDraft(name: "Crew", members: ["a"], projects: ["/repo/app"]))
    let boundObj = try #require(JSONSerialization.jsonObject(with: bound) as? [String: Any])
    #expect(boundObj["projects"] as? [String] == ["/repo/app"])

    var clearedDraft = GroupDraft(group)
    clearedDraft.projects = []
    let cleared = try JSONEncoder().encode(clearedDraft)
    let clearedObj = try #require(JSONSerialization.jsonObject(with: cleared) as? [String: Any])
    #expect(clearedObj["projects"] as? [String] == [])
}
