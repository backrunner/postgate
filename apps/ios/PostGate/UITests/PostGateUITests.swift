import XCTest

@MainActor
final class PostGateUITests: XCTestCase {
    #if !DEBUG || !targetEnvironment(simulator)
        override func setUpWithError() throws {
            throw XCTSkip("These tests require the isolated Debug simulator database.")
        }
    #endif

    private func launch() -> XCUIApplication {
        continueAfterFailure = false
        // A simulator left in landscape shows an iPad's tabs in a sidebar and changes the screenshots.
        XCUIDevice.shared.orientation = .portrait
        let app = XCUIApplication()
        app.launchEnvironment["POSTGATE_TEST_SESSION"] = UUID().uuidString
        app.launchArguments = ["-AppleLanguages", "(en)", "-AppleLocale", "en_US"]
        app.launch()
        return app
    }

    private func tap(_ target: XCUIElement, file: StaticString = #filePath, line: UInt = #line) {
        XCTAssertTrue(target.exists || target.waitForExistence(timeout: 5), "\(target)", file: file, line: line)
        target.tap()
    }

    private func shot(_ name: String) {
        let capture = XCTAttachment(screenshot: XCUIScreen.main.screenshot())
        capture.name = name
        capture.lifetime = .keepAlways
        add(capture)
    }

    private func element(_ app: XCUIApplication, _ identifier: String) -> XCUIElement {
        app.descendants(matching: .any)[identifier].firstMatch
    }

    /// Buttons whose accessibility label starts with `prefix`, such as list rows with subtitles.
    private func button(_ app: XCUIApplication, startingWith prefix: String) -> XCUIElement {
        app.buttons.matching(NSPredicate(format: "label BEGINSWITH %@", prefix)).firstMatch
    }

    /// Selects a tab from the tab bar, or from the sidebar rows an iPad can show instead.
    private func tab(_ app: XCUIApplication, _ name: String) {
        let item = app.tabBars.buttons[name].firstMatch
        let row = app.cells[name].firstMatch
        tap(item.exists ? item : row.exists ? row : app.buttons[name].firstMatch)
    }

    /// Form toggles span the whole row; only the switch itself responds to taps.
    private func flip(_ toggle: XCUIElement) {
        XCTAssertTrue(toggle.waitForExistence(timeout: 5), "\(toggle)")
        toggle.coordinate(withNormalizedOffset: CGVector(dx: 0.93, dy: 0.5)).tap()
    }

    private func reveal(_ target: XCUIElement, in app: XCUIApplication) {
        for _ in 0..<4 where !(target.exists && target.isHittable) { app.swipeUp() }
    }

    /// Ends editing with Replay's Done button on iPhone, or with the keyboard's own key on iPad.
    /// With a hardware keyboard an iPad shows no keyboard, so there's nothing to dismiss.
    private func dismissKeyboard(_ app: XCUIApplication) {
        guard UIDevice.current.userInterfaceIdiom == .pad else {
            tap(app.buttons["dismissReplayKeyboard"])
            return
        }
        let hide = app.keyboards.buttons["Hide keyboard"]
        if hide.exists, hide.isHittable { hide.tap() }
    }

    /// Chooses a rule action, scrolling to it when larger text pushes it out of view.
    private func chooseAction(_ app: XCUIApplication, _ name: String) {
        tap(app.buttons["actionKind"])
        let action = button(app, startingWith: name)
        XCTAssertTrue(button(app, startingWith: "Mock Status").waitForExistence(timeout: 5))
        reveal(action, in: app)
        tap(action)
    }

    /// Returns to the list on iPhone. On iPad the list stays visible beside the detail.
    private func back(_ app: XCUIApplication) {
        guard app.windows.firstMatch.frame.width < 700 else { return }
        tap(app.navigationBars.firstMatch.buttons.element(boundBy: 0))
    }

    /// Creates the Development group and opens a new rule with a wildcard pattern.
    private func createRule(in app: XCUIApplication) {
        tab(app, "Rules")
        tap(app.buttons["New Group"].firstMatch)
        let name = app.alerts.textFields.firstMatch
        XCTAssertTrue(name.waitForExistence(timeout: 5))
        name.typeText("Development")
        tap(app.alerts.buttons["Create"])
        XCTAssertTrue(app.navigationBars["Development"].waitForExistence(timeout: 5))
        tap(app.buttons["addRule"])
        let pattern = element(app, "rulePattern")
        tap(pattern)
        pattern.typeText("*example.test/*")
    }

    private func saveRule(in app: XCUIApplication) {
        tap(app.navigationBars.buttons["Save"])
        XCTAssertTrue(app.staticTexts["*example.test/*"].waitForExistence(timeout: 5))
    }

    private func enterURL(_ text: String, in app: XCUIApplication) -> XCUIElement {
        let url = element(app, "replayURL")
        tap(url)
        url.typeText(text)
        return url
    }

    func testExampleArchive() {
        let app = launch()
        tap(app.buttons["Try Example Requests"])
        let rows = app.descendants(matching: .any).matching(identifier: "captureRow")
        XCTAssertTrue(rows.element(boundBy: 1).waitForExistence(timeout: 6))
        XCTAssertTrue(app.buttons["Filters"].isHittable)
        // Beside the list, an iPad shows a request instead of an empty detail.
        if app.windows.firstMatch.frame.width >= 700 {
            tap(rows.element(boundBy: 1))
            XCTAssertTrue(element(app, "detailURL").waitForExistence(timeout: 4))
        }
        shot("Requests")
        tap(rows.element(boundBy: 0))
        tap(app.buttons["Response"])
        XCTAssertTrue(app.staticTexts["application/json"].firstMatch.waitForExistence(timeout: 5))
        shot("Response")
        tap(app.buttons["Overview"])
        XCTAssertTrue(element(app, "detailURL").waitForExistence(timeout: 4))
        shot("Overview")
        back(app)
        tap(rows.element(boundBy: 1))
        tap(app.buttons["Overview"])
        let export = app.buttons["Export as HAR…"]
        if !export.waitForExistence(timeout: 2) || !export.isHittable { app.swipeUp() }
        tap(export)
        XCTAssertTrue(app.alerts.buttons["Export"].waitForExistence(timeout: 4))
        tap(app.alerts.buttons["Cancel"])
        tap(app.buttons["Edit in Replay"])
        XCTAssertTrue(app.buttons["sendRequest"].waitForExistence(timeout: 5))
        XCTAssertTrue(app.buttons["sendRequest"].isEnabled)
        XCTAssertFalse(app.buttons["lastResponse"].exists)
        shot("Draft")
    }

    func testReviewAndDrop() {
        let app = launch()
        createRule(in: app)
        chooseAction(app, "Review Before Sending")
        saveRule(in: app)
        tab(app, "Replay")
        _ = enterURL("https://example.test/review", in: app)
        tap(app.buttons["sendRequest"])
        XCTAssertTrue(app.buttons["Forward"].waitForExistence(timeout: 5))
        shot("Review")
        tap(app.buttons["Drop"])
        tab(app, "Capture")
        XCTAssertTrue(app.buttons["Open Replay"].waitForExistence(timeout: 5))
        XCTAssertFalse(element(app, "captureRow").exists)
    }

    func testMockReplayAndClear() {
        let app = launch()
        XCTAssertTrue(app.buttons["Open Replay"].waitForExistence(timeout: 8))
        shot("Capture")
        createRule(in: app)
        shot("Editor")
        saveRule(in: app)
        shot("Rules")
        let toggle = app.switches["Enable *example.test/*"]
        tap(toggle)
        XCTAssertEqual(toggle.value as? String, "0")
        // Rules are disabled while a change saves.
        XCTAssertTrue(toggle.wait(for: \.isEnabled, toEqual: true, timeout: 5))
        tap(toggle)
        XCTAssertEqual(toggle.value as? String, "1")
        tab(app, "Replay")
        let url = enterURL("https://example.test/api", in: app)
        tap(app.buttons["sendRequest"])
        XCTAssertTrue(app.buttons["lastResponse"].waitForExistence(timeout: 5))
        shot("Replay")
        tab(app, "Capture")
        let row = element(app, "captureRow")
        XCTAssertTrue(row.waitForExistence(timeout: 5))
        shot("History")
        tap(row)
        XCTAssertTrue(element(app, "detailURL").waitForExistence(timeout: 5))
        shot("Details")
        tap(app.buttons["Response"])
        XCTAssertTrue(app.staticTexts["No Body"].waitForExistence(timeout: 4))
        tap(app.buttons["Edit in Replay"])
        XCTAssertTrue(app.buttons["sendRequest"].waitForExistence(timeout: 5))
        XCTAssertEqual(url.value as? String, "https://example.test/api")
        tab(app, "Capture")
        back(app)
        let search = app.searchFields.firstMatch
        tap(search)
        search.typeText("nothing-found")
        tap(app.buttons["Clear Search and Filters"])
        XCTAssertTrue(element(app, "captureRow").waitForExistence(timeout: 4))
        tap(app.buttons["captureActions"])
        XCTAssertTrue(app.buttons["Import HAR File…"].waitForExistence(timeout: 4))
        shot("CaptureActions")
        tap(app.buttons["Clear History…"])
        tap(app.buttons["Clear History"])
        XCTAssertTrue(app.buttons["Open Replay"].waitForExistence(timeout: 5))
        app.terminate()
        app.launch()
        XCTAssertTrue(app.buttons["Open Replay"].waitForExistence(timeout: 5))
        tab(app, "Rules")
        XCTAssertTrue(app.staticTexts["Development"].waitForExistence(timeout: 5))
        shot("Groups")
        // The row's switch toggles the group in place; the rest of the row opens it.
        let group = app.switches["Enable Development"]
        tap(group)
        XCTAssertEqual(group.value as? String, "0")
        XCTAssertTrue(app.navigationBars["Rules"].exists)
        tap(group)
        XCTAssertEqual(group.value as? String, "1")
        tap(app.staticTexts["Development"])
        XCTAssertTrue(app.navigationBars["Development"].waitForExistence(timeout: 5))
    }

    func testCollectionLifecycleAndPrivacy() {
        let app = launch()
        tab(app, "Replay")
        let url = enterURL("https://example.test/items", in: app)
        tap(app.buttons["replayActions"])
        tap(app.buttons["Save to Collection…"])
        XCTAssertTrue(app.navigationBars["Save Request"].waitForExistence(timeout: 5))
        shot("SaveRequest")
        tap(app.navigationBars.buttons["Save"])
        tap(app.buttons["Collections"])
        XCTAssertTrue(app.buttons["savedRequest"].waitForExistence(timeout: 5))
        shot("Collections")
        app.terminate()
        app.launch()
        tab(app, "Replay")
        tap(app.buttons["Collections"])
        tap(app.buttons["savedRequest"])
        XCTAssertTrue(url.waitForExistence(timeout: 5))
        XCTAssertEqual(url.value as? String, "https://example.test/items")
        XCTAssertFalse(app.buttons["lastResponse"].exists)
        tab(app, "Settings")
        flip(app.switches.firstMatch)
        XCTAssertEqual(app.switches.firstMatch.value as? String, "0")
        app.terminate()
        app.launch()
        tab(app, "Settings")
        XCTAssertEqual(app.switches.firstMatch.value as? String, "0")
        let erase = app.buttons["Erase Workspace…"]
        reveal(erase, in: app)
        tap(erase)
        tap(app.buttons["Erase Workspace"])
        tab(app, "Replay")
        XCTAssertTrue(app.buttons["sendRequest"].waitForExistence(timeout: 5))
        XCTAssertFalse(app.buttons["sendRequest"].isEnabled)
        tap(app.buttons["Collections"])
        XCTAssertTrue(app.buttons["Save Current Request"].firstMatch.waitForExistence(timeout: 4))
        XCTAssertFalse(app.buttons["savedRequest"].exists)
    }

    func testChangeHostRequiresReview() {
        let app = launch()
        createRule(in: app)
        tap(app.buttons["actionKind"])
        XCTAssertTrue(button(app, startingWith: "Change Host").waitForExistence(timeout: 5))
        shot("Actions")
        tap(button(app, startingWith: "Change Host"))
        let field = element(app, "ruleValue")
        tap(field)
        field.typeText("preview.test")
        saveRule(in: app)
        tab(app, "Replay")
        let url = enterURL("https://example.test/items", in: app)
        tap(app.buttons["sendRequest"])
        XCTAssertTrue(element(app, "destinationChanged").waitForExistence(timeout: 5))
        shot("Destination")
        tap(app.buttons["Drop"])
        XCTAssertTrue(app.buttons["sendRequest"].waitForExistence(timeout: 5))
        XCTAssertEqual(url.value as? String, "https://example.test/items")
        XCTAssertFalse(app.buttons["lastResponse"].exists)
    }

    func testReplayEditingAndReset() {
        let app = launch()
        tab(app, "Replay")
        let body = element(app, "replayBody")
        let send = app.buttons["sendRequest"]
        XCTAssertTrue(send.waitForExistence(timeout: 5))
        XCTAssertFalse(send.isEnabled)
        XCTAssertFalse(body.exists)
        shot("EmptyDraft")
        tap(app.buttons["replayMethod"])
        tap(app.buttons["POST"].firstMatch)
        XCTAssertTrue(body.waitForExistence(timeout: 4))
        _ = enterURL("https://example.test/items", in: app)
        tap(app.buttons["addHeader"])
        let name = app.textFields["Header name"].firstMatch
        XCTAssertTrue(name.waitForExistence(timeout: 4))
        name.typeText("Content-Type")
        tap(app.textFields["Value for Content-Type"])
        app.textFields["Value for Content-Type"].typeText("application/json")
        tap(body)
        body.typeText("{\"id\": 7}")
        shot("Editing")
        dismissKeyboard(app)
        XCTAssertTrue(send.isEnabled)
        tap(app.buttons["replayActions"])
        tap(app.buttons["Clear Request…"])
        tap(app.buttons["Clear Request"])
        XCTAssertFalse(send.isEnabled)
        XCTAssertFalse(body.exists)
    }

    func testPastingCURLImportsRequest() {
        let app = launch()
        tab(app, "Replay")
        let url = element(app, "replayURL")
        UIPasteboard.general.string =
            "curl 'https://example.test/api/items' -H 'accept: application/json' --data-raw '{\"name\":\"x\"}'"
        tap(url)
        url.tap()
        let paste = app.menuItems["Paste"].exists ? app.menuItems["Paste"] : app.buttons["Paste"]
        tap(paste.waitForExistence(timeout: 3) ? paste : app.menuItems["Paste"])
        XCTAssertTrue(element(app, "replayBody").waitForExistence(timeout: 5))
        XCTAssertEqual(url.value as? String, "https://example.test/api/items")
        XCTAssertTrue(app.textFields["Value for accept"].exists)
        shot("CURLImport")
    }

    func testThemeAndValidation() {
        let app = launch()
        tab(app, "Settings")
        tap(app.buttons["Light"])
        XCTAssertTrue(app.buttons["Light"].isSelected)
        shot("SettingsLight")
        tap(app.buttons["Dark"])
        XCTAssertTrue(app.buttons["Dark"].isSelected)
        shot("Settings")
        let privacy = app.buttons["Privacy Policy"]
        reveal(privacy, in: app)
        tap(privacy)
        XCTAssertTrue(app.staticTexts["PostGate for iPhone and iPad"].waitForExistence(timeout: 5))
        shot("Privacy")
        app.terminate()
        app.launch()
        tab(app, "Settings")
        XCTAssertTrue(app.buttons["Dark"].isSelected)
        tap(app.buttons["Automatic"])
        tab(app, "Replay")
        // Return ends editing in the URL field, with or without an on-screen keyboard.
        enterURL("not-a-url", in: app).typeText("\n")
        XCTAssertTrue(
            app.staticTexts["Enter a complete HTTP or HTTPS URL without credentials or a fragment."]
                .waitForExistence(timeout: 4))
        tap(app.buttons["sendRequest"])
        XCTAssertTrue(app.alerts.firstMatch.waitForExistence(timeout: 5))
        shot("Validation")
        tap(app.buttons["OK"])
    }
}
