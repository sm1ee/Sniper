const assert = require("node:assert/strict");
const fs = require("node:fs");
const path = require("node:path");
const vm = require("node:vm");

// Windows checkouts use CRLF, while fixture source markers use LF. Normalize
// source text only; escaped line endings in runtime payloads stay untouched.
const appSource = fs.readFileSync(path.join(__dirname, "../web/app.js"), "utf8").replace(/\r\n/g, "\n");

// Load only the named functions: running app.js itself would start the UI and
// make API requests. Top-level functions in this file end at column zero.
function loadFunctions(names, globals = {}) {
  const context = vm.createContext({ console, agentController: null, SniperScriptRule: require("../web/script-rule.js"), _historySources: null, _replaySources: null, findRunningFuzzerAttack: async () => {}, ...globals });
  if (["readApiErrorMessage", "viewSessionById", "deleteSessionById", "recordMainListenerInto", "loadOlderWebsocketFrames", "readReplaySendError"].some(name => names.includes(name))) {
    names = [...new Set([...names, "withoutIds"])];
  }
  if (names.includes("persistUiSettings")) {
    context.uiSettingsBaseline = null;
    names = [...new Set([...names, "isUiSettingsLoadSnapshot", "mergeWindowPreferences"])];
  }
  // A body line is coloured by what the whole of it reads as, a long one in parts.
  if (names.includes("buildHttpDecorations")) {
    context.LONG_BODY_LINE ??= 10000;
    names = [...new Set([...names, "httpMessageHead", "longBodyLineTokens"])];
  }
  if (names.includes("highlightBodyLine") || names.includes("longBodyLineTokens")) {
    names = [...new Set([...names, "bodyLineMode", "highlightBodyPart"])];
  }
  if (["highlightJsonLine", "highlightMarkupLine", "highlightJavaScriptLine", "longBodyLineTokens"].some(name => names.includes(name))) {
    names = [...new Set([...names, "bodyTokenPattern"])];
  }
  // What draws the HTTP table leaves out the columns a person hid, and the
  // settings keep which those are. A fixture that says nothing of it hides none.
  const columnCallers = ["renderHistory", "renderHistoryVirtual", "renderHistoryHeader", "fittedHistoryColumnWidths", "applyHistoryColumnWidths",
    "bindColumnDragAndDrop", "snapshotUiSettings", "applyUiSettingsSnapshot"];
  if (names.some(name => columnCallers.includes(name))) {
    names = [...new Set([...names, ...["shownHistoryColumns", "redrawHistoryColumns"].filter(name => !(name in globals))])];
    if (!names.includes("sanitizeHistoryHiddenColumns")) context.sanitizeHistoryHiddenColumns ??= (value) => value || [];
    if (globals.state) globals.state.historyHiddenColumns ??= [], globals.state._historyColumnsGone ??= [];
    context.HISTORY_COLUMNS_THAT_GO ??= [];
  }
  // The response pane of HTTP also shows the files of a source map, and the
  // start of a body that the editor cannot take whole.
  if (names.some(name => ["renderMessagePanes", "renderViewTabs", "buildMessagePresentation", "shownHistoryResponseView"].includes(name))) {
    names = [...new Set([...names, ...["shownHistoryResponseView", "historyHasSources", "historySources", "shownStart"].filter(name => !(name in globals))])];
    context.LONGEST_SHOWN_BODY ??= 10 * 1024 * 1024;
  }
  if (names.includes("renderReplayResponseView")) context.replayResponsePlaces ??= new Map(), context._replayResponseShown ??= null;
  // Replay's response has the same list.
  if (names.some(name => ["renderReplay", "renderReplayResponseOnly", "renderReplayViewContent", "renderReplayResponseView", "renderReplayViewTabs", "syncReplayResponsePreview", "replayChangesHost"].includes(name))) {
    names = [...new Set([...names, ...["shownReplayResponseView", "shownResponseView", "responseRenders", "replaySources", "shownStart"].filter(name => !(name in globals))])];
    context.LONGEST_SHOWN_BODY ??= 10 * 1024 * 1024;
  }
  if (names.includes("shownReplayResponseView") || names.includes("historyHasSources")) names = [...new Set([...names, "responseHasSources"])];
  if (names.includes("replaySources") || names.includes("historySources")) names = [...new Set([...names, "createResponseSources"])];
  // An answer that is still open is read again while its row is on screen.
  if (names.some(name => ["renderDetail", "canReuseSelectedHistoryRecord", "flushTransactionDeltas"].includes(name))) {
    names = [...new Set([...names, ...["answerIsOpen", "followOpenAnswer"].filter(name => !(name in globals))])];
    context._openAnswerTimer ??= 0;
  }
  // The frames of a connection can be searched. A fixture without a field for it has no search.
  if (names.some(name => ["renderWebsocketFrameTable", "moveFrameSelection"].includes(name))) {
    names = [...new Set([...names, ...["shownWebsocketFrames"].filter(name => !(name in globals))])];
    context.foundWebsocketFrames ??= {};
    if (globals.els) globals.els.websocketFrameMeta ??= {};
  }
  // The settings say how Replay's two panes lie.
  if (names.includes("applyUiSettingsSnapshot")) {
    names = [...new Set([...names, ...["clamp", "sanitizeReplayRequestPercent", "applyReplayArrangement", "centreWithin"].filter(name => !(name in globals))])];
  }
  // A finding's pane opens with a selection, and its row stays in sight.
  if (names.some(name => ["renderFindingDetailLoading", "showFindingDetail", "findingsArrowNav"].includes(name))) {
    names = [...new Set([...names, ...["openFindingDetailPane", "keepFindingInView"].filter(name => !(name in globals))])];
  }
  // More than one finding can be chosen, and whatever draws the list says which.
  if (names.some(name => ["renderFindingsVirtual", "updateFindingsSelection", "findingsArrowNav", "clearFindingDetail"].includes(name))) {
    names = [...new Set([...names, ...["chosenFindings", "markChosenFindings", "chooseFinding"].filter(name => !(name in globals))])];
    // A fixture's table that finds one row by its id has no others to unmark.
    const body = globals.els?.findingsBody;
    if (body?.querySelector) body.querySelectorAll ??= () => [];
  }
  // A session left keeps what is unsaved in Scope, Replace and Settings. A
  // fixture that says nothing of it has none.
  if (names.includes("reloadSessionWorkspace") && !names.includes("keepUnsavedEdits")) {
    context.keepUnsavedEdits ??= () => {};
    context.showSearches ??= () => {};
    context.restoreUnsavedEdits ??= () => {};
  }
  // Nor has it a place to come back to.
  if (names.includes("reloadSessionWorkspace") && !names.includes("keepPlace")) {
    context.keepPlace ??= () => {};
    context.loadTransactionsWhereLeft ??= () => context.loadTransactions(false);
  }
  if (names.some(name => ["tableArrowStep", "isEditableTarget"].includes(name))) names = [...new Set([...names, "keepsArrows"])];
  if (names.includes("loadTransactions")) names = [...new Set([...names, "heldHistoryRows"])];
  // The editor of Replace rules. A fixture without a code editor has no scripts.
  if (names.includes("syncMatchReplaceEditor")) {
    names = [...new Set([...names, "syncRuleFields", "noteMatchReplaceEdit", "editMatchReplaceRule"])];
    if (!names.includes("showRuleError")) context.showRuleError ??= () => {};
  }
  if (names.includes("renderMatchReplaceRules")) {
    names = [...new Set([...names, "focusRuleEditor", "ruleErrorText"])];
    if (!names.includes("renderRuleCode")) context.renderRuleCode ??= () => {};
  }
  // A button that is still there after its work has the focus again. What the
  // focus goes to otherwise is in goes-on-focus.test.cjs.
  if (!names.includes("goOnHere")) {
    context.goOnHere ??= (from) => { if (context.document?.activeElement === context.document?.body) from?.focus?.({ preventScroll: true }); };
  }
  if (!names.includes("goOnWhereLed")) context.goOnWhereLed ??= () => {};
  if (!names.includes("leaveCaret")) context.leaveCaret ??= () => {};
  if (!names.includes("letGoOfKeys")) context.letGoOfKeys ??= () => {};
  // No result of a check was left in a fixture that says nothing of it.
  if (!names.includes("dropLeftCheck")) context.dropLeftCheck ??= () => {};
  if (!names.includes("letGoOfReplayKeys")) context.letGoOfReplayKeys ??= () => {};
  // A quit and an update ask about the same edits.
  if (["flushBeforeNativeClose", "performSelfUpdate"].some(name => names.includes(name)) && !names.includes("askAboutUnsavedEdits")) {
    context.askAboutUnsavedEdits ??= () => false;
  }
  // So does the browser, before its tab closes.
  if (names.includes("flushWorkspaceStateOnUnload") && !names.includes("sessionsWithUnsavedEdits")) {
    context.sessionsWithUnsavedEdits ??= () => [];
  }
  if (names.includes("askAboutUnsavedEdits")) names = [...new Set([...names, "sessionsWithUnsavedEdits"])];
  // What Pretty laid out is kept for the editor's history. A fixture without an editor has none.
  if (names.includes("replayRequestEditorText")) context.laidOutDraft ??= {};
  // A tool without a result says why.
  if (names.includes("markEmptyDecoderOutputs")) names = [...new Set([...names, "decoderOutputsNote"])];
  // An empty response pane of Replay says whether the request changed since.
  if (["renderReplay", "renderReplayEmptyResponse", "renderReplayResponseOnly", "clearReplayResponseForDraftChange", "keepUnsentReplayEdit", "sendReplay"].some(name => names.includes(name))) {
    names = [...new Set([...names, ...["earlierReplaySend", "renderEarlierReplaySend", "replayTabIsAt", "replayEntryTarget", "replayRequestTextsEquivalent"].filter(name => !(name in globals))])];
    context.REPLAY_REQUEST_CHANGED ??= "The request changed since its response";
    context._replaySendControllers ??= new Map();
  }
  // Settings asks whether sniper-cli is on PATH each time it opens.
  if (names.includes("openDisplaySettingsModal") && !names.includes("loadCliPathStatus")) context.loadCliPathStatus ??= () => {};
  // Whatever shows or leaves a finding draws the line that says what came of
  // sending it again. A fixture without that line has none.
  if (names.some(name => ["renderFindingDetailLoading", "showFindingDetail", "clearFindingDetail"].includes(name))) {
    names = [...new Set([...names, ...["showFindingCheck", "showFindingSending"].filter(name => !(name in globals))])];
  }
  if (names.includes("showFindingDetail")) names = [...new Set([...names, "showFindingText"])];
  if (names.includes("loadFindings")) context.refreshOpenFinding ??= async () => {};
  // A send says which headers were typed without a space after the colon.
  if (["sendReplayTabsAtOnce", "runFuzzerAttack", "interceptForwardPayload"].some(name => names.includes(name))) {
    names = [...new Set([...names, ...["unspacedHeaders", "splitRawHttpMessage"].filter(name => !(name in globals))])];
  }
  if (names.includes("replayChangesHost")) names = [...new Set([...names, "compareResponses"])];
  if (names.includes("renderSequencePanel")) {
    names = [...new Set([...names, "renderSequenceRuns", "sequenceRunStatusLabel", "sequenceDisplayName"])];
  }
  const attackCallers = ["renderFuzzer", "renderFuzzerSetup", "renderFuzzerResultsWorkflow", "followRestoredFuzzerAttack"];
  if (names.some(name => attackCallers.includes(name))) names = [...new Set([...names, "fuzzerFailedText", "fuzzerFailedCount"])];
  if (names.includes("visibleFuzzerResults")) names = [...new Set([...names, "fuzzerResultStatus"])];
  if (names.includes("readFuzzerWorkspace") || names.includes("resetSessionScopedUiState")) names = [...new Set([...names, "fuzzerDraftOptions"])];
  if (names.includes("renderSequencePanel") && !names.includes("keepSequencePaste")) names = [...names, "keepSequencePaste"];
  if (names.includes("renderSequencePanel") || names.includes("syncSequenceStepFromDom")) {
    names = [...new Set([...names, "sequenceShownText", "sequenceStoredText", "rawRequestWithBinaryBody", "rawRequestWithBase64Body", "withLineEndingsOf", "renderSequenceStepNotes", "sequenceTargetOrigin",
      "followSequenceStepEdit", "setSequenceStepScheme", "setSequenceStepServer", "isLikelyIpv6Literal", "validateManualRepeaterTargetInput", "explicitAuthorityPort", "normalizeFuzzerTargetOverride", "normalizeRepeaterTargetInput", "authorityToTargetState", "normalizePortValue", "stripIpv6Brackets", "defaultHttpPortForScheme", "urlTargetOfEdit", "requestUrlTarget"])];
  }
  // A new draft of the Fuzzer asks whose sign-in it has.
  if (["openFuzzerFromReplay", "openFuzzerFromRecord", "openFuzzerFromPacket", "readFuzzerSavedRun"].some(name => names.includes(name)) && !("nameFuzzerSignIn" in globals)) {
    names = [...new Set([...names, "nameFuzzerSignIn"])];
  }
  if (["resetFuzzer", "confirmFuzzerReset"].some(name => names.includes(name))) names = [...new Set([...names, "openedFuzzerBase"])];
  if (names.includes("updateFuzzerRequestText")) {
    names = [...new Set([...names, "followFuzzerRequestEdit", "bindFuzzerTarget", "fuzzerRequestAuthorityFromText",
      "urlTargetOfEdit", "requestUrlTarget", "splitRawHttpMessage"])];
  }
  if (["activeFuzzerTargetForRequest", "openFuzzerFromReplay", "readFuzzerWorkspace", "snapshotFuzzerWorkspace", "setFuzzerTransport", "updateFuzzerRequestText", "runFuzzerAttack"].some(name => names.includes(name))) {
    names = [...new Set([...names, ...["fuzzerAuthoritiesMatch", "bindFuzzerTarget", "fuzzerRequestAuthorityFromText",
      "fuzzerAuthorityFromSavedValue", "normalizeFuzzerTargetAuthority", "defaultHttpPortForScheme", "targetStatesEquivalent", "joinAuthority", "httpRequestAuthoritiesEquivalent",
      "normalizeHttpRequestAuthority", "authorityToTargetState", "normalizeFuzzerTargetOverride"].filter(name => !(name in globals))])];
  }
  if (names.includes("renderToolPanels") && !("openFirstSequence" in globals)) context.openFirstSequence = context.openLastSequenceRun = () => {};
  if (names.includes("applyWorkspaceState") && !names.includes("takeBackReplaySends")) context.takeBackReplaySends ??= () => {};
  const hexCallers = ["replayRequestHexText", "renderReplay", "renderReplayResponseOnly", "renderReplayViewContent", "updateReplaySearchPane"];
  if (names.some(name => hexCallers.includes(name))) {
    names = [...new Set([...names, "replayHexTextSource", "replayHexPageText", "syncReplayHexPager"])];
  }
  const replaySizeCallers = ["createReplayTab", "applyCurlImport", "syncReplayRequestTextFromEditor", "preserveActiveHttpReplayDraftBeforeNavigation", "renderReplay", "changeReplayMethod", "setReplayHeader", "saveWorkspaceState"];
  if (names.some(name => replaySizeCallers.includes(name))) {
    names = [...new Set([...names, "replayRequestSizeError", "canStoreReplayRequest", "replayRequestEditCandidate", "acceptReplayRequestEdit"])];
  }
  if (names.includes("saveWorkspaceState")) {
    context.workspaceAnswerSizes ??= new WeakMap();
    names = [...new Set([...names, "savedReplayAnswers", "workspaceAnswerBytes", "utf8ByteLength"])];
  }
  if (names.includes("syncReplayRequestTextFromEditor")) {
    names = [...new Set([...names, "followReplayRequestUrl", "urlTargetOfEdit", "requestUrlTarget"])];
  }
  // The parse and the Replay editor write a body's length into the request text.
  if (names.some(name => ["parseEditableRawRequest", "replayRequestEditCandidate"].includes(name))) {
    names = [...new Set([...names, "rawRequestWithContentLength", "namesARequestHost", "beginsWithAChunk"])];
    context.URL ??= URL;
  }
  // The Replay editor shows a binary body as bytes and keeps the draft in Base64.
  const binaryBodyCallers = ["replayRequestEditorText", "replayEditorShowsDraft", "syncReplayRequestTextFromEditor",
    "changeReplayMethod", "acceptReplayRequestEdit", "renderReplay", "renderReplayViewContent"];
  if (names.some(name => binaryBodyCallers.includes(name))) {
    names = [...new Set([...names, "replayTabBodyIsBinary", "replayDraftFromEditor", "replayDraftShown",
      "rawRequestWithBinaryBody", "rawRequestWithBase64Body", "binaryBodyText", "binaryBodyBase64"])];
  }
  // A run says how far it is, by the line of the checks, and Stop is its button.
  if (names.includes("runCurrentSequence")) {
    names = [...new Set([...names, "stopSequenceRun", "syncSequenceRunButton", "renderSequenceRuns", "sequenceRunStatusLabel", "sequenceDisplayName"])];
    context.SniperAtOnce ??= require("../web/at-once.js");
    context.replayDialogHost ??= () => ({ newId: () => "run-1", request: (path, options) => context.fetch(path, options) });
    if (context.document) context.document.createElement ??= () => ({ textContent: "", classList: { toggle() {} }, setAttribute() {} });
  }
  // The same for a Sequence draft.
  if (names.some(name => ["selectSequence", "createNewSequence", "openFirstSequence", "refreshSequences", "runCurrentSequence"].includes(name))) {
    names = [...new Set([...names, ...["openSequenceDraft", "savedOver", "changedElsewhere"].filter(name => !(name in globals))])];
  }
  // A Scope draft keeps which lists it began from, and its save names them.
  if (names.some(name => ["saveTargetScope", "renderTarget"].includes(name))) {
    names = [...new Set([...names, ...["scopeLists", "scopePatternLines", "savedOver", "changedElsewhere"].filter(name => !(name in globals))])];
  }
  // The Fuzzer reads its draft beside the server that is given, as Replay does.
  if (names.includes("parseFuzzerRequestTemplate")) {
    names = [...new Set([...names, ...["fuzzerDraftBase", "replayDraftBase", "namesARequestHost", "joinAuthority",
      "normalizeFuzzerTargetOverride"].filter(name => !(name in globals))])];
  }
  // What reads the text of a Replay tab gives it the tab's own server.
  if (names.some(name => ["deriveRepeaterRequest", "replayRequestEditCandidate", "replayTabSend", "sendReplay", "followRedirect",
    "openFuzzerFromReplay", "duplicateReplayTab"].includes(name))) {
    names = [...new Set([...names, ...["replayDraftBase", "namesARequestHost", "joinAuthority"].filter(name => !(name in globals))])];
    context.URL ??= URL;
  }
  // What sends a tab of Replay looks at the fields of its target first.
  if (names.some(name => ["sendReplay", "sendReplayTabsAtOnce"].includes(name)) && !("replayTargetFieldsAreValid" in globals)) {
    names = [...new Set([...names, "replayTargetFieldsAreValid"])];
  }
  // A refused save of the Replace rules reads them again.
  if (names.some(name => ["saveMatchReplaceRules", "saveMatchReplaceSwitch"].includes(name))) {
    names = [...new Set([...names, "adoptNewerMatchReplaceRules", "putRuleEditsOnTop"])];
  }
  // A page in another charset is read as text by whatever shows a body.
  if (names.some(name => ["renderBody", "prettyFormat", "responseRenderModel", "copyMessageContentForRecord",
    "buildPacketMessagePresentation", "packetActionReason", "runPacketMenuAction"].includes(name))) {
    names = [...new Set([...names, "readableMessage"])];
    context.TextDecoder ??= TextDecoder;
    context.Uint8Array ??= Uint8Array;
    context.atob ??= atob;
  }
  // What takes a captured request keeps the place it went to.
  if (names.some(name => ["openFuzzerFromRecord", "openFuzzerFromPacket", "sendRecordToSequence"].includes(name))) {
    names = [...new Set([...names, "draftOfCapturedRequest", ...(names.includes("sendRecordToSequence") ? ["openFirstSequence", "openSequenceDraft"] : [])])];
  }
  if (names.includes("draftOfCapturedRequest")) {
    context.URL ??= URL;
    names = [...new Set([...names, ...["headerValue", "normalizedHeaders", "headerNameEquals", "httpRequestAuthoritiesEquivalent",
      "normalizeHttpRequestAuthority", "authorityToTargetState", "stripIpv6Brackets", "normalizePortValue", "defaultHttpPortForScheme",
      "normalizeFuzzerTargetOverride", "normalizeRepeaterTargetInput", "fuzzerTargetAuthorityFromEditableRequest"]
      .filter(name => !(name in globals))])];
  }
  // A copied command says what its library changes in the URL.
  if (names.includes("fuzzerTransportState")) names = [...new Set([...names, "requestUrlTarget"])];
  if (names.some(name => ["renderFuzzerTransport", "fuzzerRunControls"].includes(name))) names = [...new Set([...names, "fuzzerServerError"])];
  if (names.includes("requestFormatExportBlockedReason")) context.state ??= {};
  if (names.some(name => ["requestToPython", "requestToFetch", "requestToPowerShell", "requestFormatExportBlockedReason"].includes(name))) {
    names = [...new Set([...names, ...["encodedUrlNote", "rawPathFromUrlString", "beginsWithAChunk", "binaryBodyText"].filter(name => !(name in globals))])];
  }
  // The preview goes where the engine does with a Host that names no server.
  if (names.includes("fuzzerSetupPreflight") && !names.includes("namesARequestHost")) names = [...names, "namesARequestHost"];
  if (names.includes("init")) for (const name of ["takeOverAutoContentLength", "keepUnsavedEdits", "currentSessionId", "showSearches"]) context[name] ??= () => {};
  // What reads HTTP history reads the hosts that were not read too.
  for (const name of ["loadUnreadHosts", "scheduleUnreadHosts", "renderUnreadHosts", "renderHistoryFirst"]) context[name] ??= () => {};
  if (names.includes("connectEvents")) names = [...new Set([...names, "followMatchReplaceChange"])];
  if (names.includes("parseCurlCommand")) {
    names = [...new Set([...names, "parseCurlFormField", "pathWithoutDotSegments", "rawPathFromUrlString"])];
    context.btoa ??= btoa;
  }
  // The Fuzzer editor shows a binary body as bytes and keeps the draft in Base64.
  const fuzzerBodyCallers = ["renderFuzzer", "fuzzerRequestTextForAction", "markFuzzerPosition", "markFuzzerEditorSelection",
    "fuzzerMarkerRemoval", "removeFuzzerEditorPosition", "clearFuzzerMarkers", "runFuzzerAttack", "readFuzzerSavedRun"];
  if (names.some(name => fuzzerBodyCallers.includes(name))) {
    names = [...new Set([...names, "fuzzerBodyIsBinary", "fuzzerShownText", "fuzzerStoredText", "fuzzerDraftShowsBytes",
      "fuzzerMarkerDraft", "fuzzerBaseRequestFor"])];
  }
  // What draws rows again lets them slide. The rows of a fixture do not move.
  if (names.some(name => ["showToast", "showActionToast"].includes(name))) names = [...new Set([...names, "expireToast"])];
  const moving = ["renderSessionSidebar", "renderInterceptRules", "renderSequencePanel", "renderReplayTabs", "animateReplayTabStrip", "expireToast"];
  if (names.some(name => moving.includes(name))) {
    names = [...new Set([...names, ...["trackMoves", "slideIn", "prefersReducedMotion"].filter(name => !(name in globals))])];
  }
  if (names.includes("renderTarget")) {
    names = [...new Set([...names, ...("slideHeight" in globals ? [] : ["slideHeight"])])];
  }
  // A fixture's tabs are named by what it says a label is: they go nowhere.
  if (names.includes("renderReplayTabs")) {
    context.replayTabHosts ??= () => {};
    context.replayTabStripLabel ??= (tab) => context.replayTabLabel(tab);
  }
  // tests/replay-send-button.test.cjs has what Send and the arrows show.
  for (const name of ["syncReplaySendButton", "syncReplayHistoryButtons"]) context[name] ??= () => {};
  context.replayWaitText ??= () => "";
  // A confirmation is taken away once it has gone out of view: at once here.
  if (names.includes("showConfirmDialog")) {
    names = [...new Set([...names, "openOneUseDialog"])];
    context.MOTION ??= { duration: 0 };
    context.setTimeout ??= (callback) => { callback(); };
  }
  // The Session table names a session as the sidebar does, and a severity as
  // the Findings table does.
  if (names.includes("renderDashboard")) names = [...new Set([...names, "sessionCapturePaused", "severityLabel"])];
  // Whatever says where a session's traffic comes from asks these. A fixture
  // that supplies one of its own keeps it.
  const feedCallers = ["renderDashboard", "sessionSidebarRow", "syncHttpCapturePill", "emptySessionMessage",
    "emptySessionActions", "showSessionContextMenu", "sessionFeedMenuItems", "updateProxyStatusIndicator"];
  // An empty history offers what makes traffic reach the session.
  if (names.includes("renderHistory") && !("emptySessionActions" in globals)) names = [...new Set([...names, "emptySessionActions"])];
  if (names.some(name => feedCallers.includes(name))) {
    const feed = ["sessionFeed", "mainProxyPort", "mainListenerSession", "sessionProxyAddress", "recordHereLabel",
      "sessionFeedMenuItems", "sessionMakerMark", "sessionGroupMenuItems"];
    names = [...new Set([...names, ...feed.filter(name => !(name in globals))])];
  }
  // Both know the session on screen, and so whether its capture is saved.
  if (names.some(name => ["applySessionActivity", "updateProxyStatusIndicator"].includes(name)) && !("renderUnsavedCapture" in globals)) {
    names = [...new Set([...names, "renderUnsavedCapture"])];
  }
  // A row says under its name what the list's menu chose from what it offers.
  if (names.includes("sessionSidebarRow")) names = [...new Set([...names, "sessionRowDetail", "sessionDay", "sessionIdentity", "sessionCapturePaused"])];
  if (names.some(name => ["showSessionViewMenu", "toggleSessionRowDetail"].includes(name))) {
    names = [...new Set([...names, "sessionRowDetailChoices"])];
  }
  // The draft's text holds a list for each position, and the editor shows one.
  if (names.some(name => ["applyFuzzerPayloadList", "updateFuzzerPayloadsText", "initFuzzerSetupControls"].includes(name))) {
    names = [...new Set([...names, ...["fuzzerPayloadsThatFit", "updateFuzzerPayloadsText", "fuzzerPayloadCount"].filter(name => !(name in globals))])];
    context.TextEncoder ??= TextEncoder;
    context.SniperFuzzerWorkflow ??= require("../web/fuzzer-workflow.js");
  }
  const listCallers = ["renderFuzzerPayloadsEditor", "renderFuzzerSetup", "fuzzerSetupPreflight", "applyFuzzerPayloadList", "askFuzzerPayloadMode", "runFuzzerAttack"];
  if (names.some(name => listCallers.includes(name))) {
    names = [...new Set([...names, ...["shownFuzzerPayloadList", "fuzzerPayloadListText", "fuzzerPayloadsTextWith", "fuzzerPayloadsOf",
      "splitFuzzerPayloadLines", "renderFuzzerPayloadLists", "renderFuzzerPayloadsEditor"].filter(name => !(name in globals))])];
  }
  if (names.some(name => [...listCallers, "readFuzzerSavedRun"].includes(name))) context.SniperFuzzerWorkflow ??= require("../web/fuzzer-workflow.js");
  // Parts of the Fuzzer and of Sequence that other parts of them call.
  for (const [callers, called] of [
    [["visibleFuzzerResults", "renderFuzzerResultsVirtual"], ["fuzzerResultOdd", "fuzzerResultMetric"]],
    [["renderEmptyFuzzerResults", "renderFuzzerResultsVirtual"], ["syncFuzzerColumns", "fuzzerShortNote", "readFuzzerShownValues"]],
    [["hideFuzzerDetailPanel", "selectFuzzerResultIndex", "showFuzzerResultDetail"], ["showFuzzerDetailPanel"]],
    [["renderFuzzerResultsWorkflow"], ["fuzzerCompareLabel"]],
    [["initFuzzerSetupControls"], ["askFuzzerPayloadMode", "offerFuzzerPayloads"]],
    [["renderFuzzerSetup"], ["displayHost", "defaultSummaryPortForScheme", "extractHostPort"]],
    [["fuzzerSetupPreflight", "syncFuzzerColumns"], ["jsonArray"]],
    [["syncFuzzerColumns", "visibleFuzzerResults"], ["fuzzerShownValues", "fuzzerShownValue", "fuzzerResultsWorkflowState", "currentSessionId"]],
    [["markSequenceDraftDirty", "renderSequencePanel"], ["syncSequenceSaveButton"]],
    [["openFirstSequence", "selectSequence", "deleteSequence"], ["openLastSequenceRun"]],
  ]) {
    if (names.some(name => callers.includes(name))) {
      names = [...new Set([...names, ...called.filter(name => !(name in globals))])];
    }
  }
  // Whatever asks HTTP history's filter asks since when it shows rows.
  if (names.some(name => ["createHistoryQueryState", "summaryMatchesActiveHistoryFilters", "renderHistory", "historyEmptyMessage",
    "hydrateFilterForm", "applyFilterSettings"].includes(name))) {
    names = [...new Set([...names, ...["historySince", "historySinceTime"].filter(name => !(name in globals))])];
    if (!("currentSessionId" in globals)) context.currentSessionId ??= () => "fixture-session";
  }
  // Whatever draws or moves a folder asks where Default is among the groups.
  if (names.some(name => ["renderSessionSidebar", "dropSidebarGroup", "renameSessionGroup"].includes(name))) {
    names = [...new Set([...names, ...["sessionFolderOrder", "sessionSidebarLayout"].filter(name => !(name in globals))])];
  }
  // Whatever places a session in the list asks which order the list is in.
  if (names.some(name => ["sessionSidebarLayout", "sidebarDropTarget", "dropSidebarSession"].includes(name))) {
    names = [...new Set([...names, "sessionSortOrder"])];
  }
  // The Replay strip draws its tabs by row and by group, and whatever picks the
  // next tab picks one that is on it.
  const stripCallers = ["renderReplayTabs", "getReplayTabVisualOrder", "closeRepeaterTab", "commitReplayTabDrag", "showReplayTabMenu"];
  if (names.some(name => stripCallers.includes(name))) {
    names = [...new Set([...names, ...["getReplayTabVisualOrder", "replayTabRow", "shownReplayTabs", "gatherReplayTabGroups",
      "replayGroupTabs", "replayTabsWith", "selectReplayTabs"].filter(name => !(name in globals))])];
  }
  // Intercept shows a held binary body as bytes through the raw build and parse.
  const rawBodyCallers = ["buildEditableRawRequest", "parseEditableRawRequest", "buildEditableRawResponse", "parseEditableRawResponse"];
  if (names.some(name => rawBodyCallers.includes(name))) {
    names = [...new Set([...names, "binaryBodyText", "binaryBodyBase64"])];
  }
  // A Fuzzer draft's base made anew keeps the way its body is read.
  if (names.some(name => ["bindFuzzerTarget", "setFuzzerTransport", "runFuzzerAttack", "renderFuzzer"].includes(name))) {
    names = [...new Set([...names, ...["keepFuzzerBase", "fuzzerDraftForEdit", "fuzzerBodyIsBinary"].filter(name => !(name in globals))])];
  }
  // Whatever shows or takes a body asks which charset it is a text in.
  if (names.some(name => ["readableMessage", "binaryBodyText", "binaryBodyBase64", "rawRequestWithBinaryBody", "sequenceShownText",
    "fuzzerShownText", "fuzzerStoredText", "keepFuzzerBase", "forwardSelectedIntercept", "forwardSelectedResponseIntercept"].includes(name))) {
    names = [...new Set([...names, "binaryBodyText", "binaryBodyBase64", ...["charsetTable", "bodyCharset", "charsetOfBody", "charsetSequenceAt",
      "charsetText", "charsetBytes", "messageForEdit", "isTextType", "declaredCharset", "base64ToBytes", "splitRawHttpMessage", "headerValue",
      "normalizedHeaders", "headerNameEquals"].filter(name => !(name in globals))])];
    context.charsetTables = new Map();
    context.openedCharsets = new WeakMap();
    context.TextDecoder ??= TextDecoder;
    context.TextEncoder ??= TextEncoder;
    context.atob ??= atob;
    context.btoa ??= btoa;
  }
  // Rows that come in above the list, and a reload of it, keep the place in it.
  if (names.includes("mergeHistoryItems")) {
    names = [...new Set([...names, ...["holdHistoryScroll", "compareHistorySequence", "canUseSequenceCursorForHistoryPaging"]
      .filter(name => !(name in globals))])];
  }
  if (names.includes("applyLiveSummaryUpdate") && !("observeAnnotationRevision" in globals)) {
    names = [...new Set([...names, "observeAnnotationRevision"])];
    context.annotationSaveVersion ??= 0;
  }
  if (names.includes("loadTransactions")) {
    names = [...new Set([...names, ...["holdHistoryScroll", "heldHistoryRange", "sequenceCursorAfter", "canUseSequenceCursorForHistoryPaging"]
      .filter(name => !(name in globals))])];
  }
  // The count on the Findings tab also tells how much of it the list holds.
  if (names.includes("updateFindingsBadge")) names = [...new Set([...names, "updateFindingsLimitNote"])];
  // Findings name their category one way, and count what is Critical or High.
  if (names.some(name => ["renderFindingsVirtual", "renderFindings", "getFilteredFindings", "ensureFindingsCategoryOption", "showFindingDetail"].includes(name))) {
    names = [...new Set([...names, ...["findingCategoryName"].filter(name => !(name in globals))])];
    context.FINDING_CATEGORY_NAMES ??= new Map(Object.entries({ ...context.BUILTIN_RULE_LABELS, agent: "Agent" }));
  }
  if (names.some(name => ["loadFindings", "handleFindingEvent"].includes(name))) names = [...new Set([...names, "isSevereFinding"])];
  if (names.some(name => ["updateFindingsBadge", "commitFindingsBadgeCount", "resetFindingsUiState"].includes(name))) context.findingsBadgeSevere ??= false;
  if (names.includes("syncQuickToggle") && !names.includes("renderFindings")) {
    context.findingsData ??= [];
    context.renderFindings ??= () => {};
  }
  // The Findings list puts the same finding on one row.
  if (names.includes("renderFindings") && !("groupFindings" in globals)) {
    names = [...new Set([...names, "groupFindings", ...["displayHost", "extractHostPort", "defaultSummaryPortForScheme"].filter(name => !(name in globals))])];
  }
  // The lists read on a timer write their rows through one function.
  const rowWriters = ["renderFindings", "renderFindingsVirtual", "renderOastCallbacks", "renderIntercepts", "renderResponseIntercepts"];
  if (names.some(name => rowWriters.includes(name)) && !("writeRows" in globals)) names = [...new Set([...names, "writeRows"])];
  // The Settings form is filled through one function, which knows what was typed.
  if (names.some(name => ["renderProxySettings", "renderOastSettingsControls"].includes(name))) {
    names = [...new Set([...names, "fillProxySetting"])];
  }
  if (names.includes("renderProxySettings")) {
    names = [...new Set([...names, "connectElsewhereRow", "connectElsewhereRowsValue", "renderConnectElsewhere", "readConnectElsewhere",
      "changeConnectElsewhereRow"])];
  }
  // Both places that show the root certificate say until when it is valid.
  if (names.some(name => ["renderProxySettings", "_applySettings"].includes(name))) {
    names = [...new Set([...names, "certificateDay"])];
  }
  // The two Intercept queues say when each message was held.
  if (names.some(name => ["renderIntercepts", "renderResponseIntercepts"].includes(name)) && !("formatHeldTime" in globals)) {
    names = [...new Set([...names, "formatHeldTime"])];
  }
  // Pane and column resizers share one drag-session helper.
  const dragResizers = [
    "bindFindingsColumnResizers", "initFindingsResizer", "initFuzzerResizers",
    "bindTableColumnResizers", "bindListDetailResizer", "bindServiceMapResizer",
    "bindSessionSidebarResizer", "initFrameDetailResizer", "bindWsColumnResizers",
    "bindHistoryColumnResizers", "bindWorkbenchStackResizer", "bindPaneResizer",
    "bindWebsocketPaneResizer", "bindWebsocketStackResizer",
  ];
  if (names.some(name => dragResizers.includes(name))) {
    names = [...new Set([...names, "startDragResize", "bindHorizontalWidthResizer"])];
  }
  if (names.some(name => ["editInterceptRule", "saveInterceptRuleFromRow", "toggleInterceptRuleEnabled"].includes(name))) {
    names = [...new Set([...names, "interceptRuleRowValues", "patchInterceptRule"])];
  }
  // The edits of held messages go with the session they were typed in.
  if (names.includes("resetSessionScopedUiState")) context.clearInterceptDrafts ??= () => {};
  if (names.includes("runInterceptMenuAction")) {
    names = [...new Set([...names, ...["interceptDraftForReplay", "openHeldRequestInReplay"].filter(name => !(name in globals))])];
  }
  // Request and response intercept queues share one queue loader/action helper.
  const interceptQueueCallers = [
    "loadIntercepts", "loadResponseIntercepts", "loadInterceptDetail", "loadResponseInterceptDetail",
    "forwardSelectedIntercept", "dropSelectedIntercept",
    "forwardSelectedResponseIntercept", "dropSelectedResponseIntercept",
  ];
  if (names.some(name => interceptQueueCallers.includes(name))) {
    names = [...new Set([...names, "interceptQueueSpec", "loadInterceptQueue", "loadInterceptQueueDetail", "performSelectedInterceptAction", "takeHeldMessageOffScreen", "heldMessageAfter", "interceptForwardPayload", "unspacedHeaders", "splitRawHttpMessage"])];
  }
  // A search finds a request by its URL and by its first line too.
  if (names.includes("summaryMatchesActiveHistoryFilters") && !names.includes("summaryQuickSearchHaystack") && !("summaryQuickSearchHaystack" in globals)) {
    context.summaryQuickSearchFinds ??= () => false;
  } else if (names.some(name => ["websocketSummaryMatchesCurrentQuery", "getFilteredFindings"].includes(name))) {
    names = [...new Set([...names, "websocketSummarySearchHaystack", "findsAddress", "displayHost", "defaultSummaryPortForScheme", "extractHostPort"].filter(name => !(name in globals)))];
  } else if (names.some(name => ["summaryMatchesActiveHistoryFilters", "summaryQuickSearchHaystack", "summaryQuickSearchFinds"].includes(name))) {
    names = [...new Set([...names, "summaryQuickSearchFinds", "findsAddress", "summaryQuickSearchHaystack", "displayHost",
      "defaultSummaryPortForScheme", "extractHostPort", "inferMimeType", "formatSize"].filter(name => !(name in globals)))];
  }
  // The list asks what a search of the bodies found.
  if (names.some(name => ["createHistoryQueryState", "summaryMatchesActiveHistoryFilters", "historyEmptyMessage"].includes(name))) {
    names = [...new Set([...names, "historyBodySearch"])];
  }
  // The panes' menus ask the editor for its selection; these fixtures have none.
  context.offerMenuEdits ??= () => {};
  context.paneMenuPlace ??= () => null;
  context.hidePortNotes ??= () => {};
  context.HISTORY_TEXT_NOT_FOUND = "Not found in hosts, paths and headers.";
  context.HISTORY_ONLY_TUNNELS = appSource.match(/const HISTORY_ONLY_TUNNELS = "([^"]+)"/)?.[1];
  context.HISTORY_BODY_HITS_MAX = 5000;
  // Forward and the queue's menu read a held message from its editor, and
  // whatever changes the selection keeps an edit that is there.
  if (names.includes("toggleIntercept")) {
    if (!names.includes("loadIntercepts")) context.forwardInterceptEdits ??= async () => {};
    else names = [...new Set([...names, "forwardInterceptEdits"])];
  }
  const interceptDraftCallers = [...interceptQueueCallers, "runInterceptMenuAction", "loadInterceptForMenu", "selectInterceptQueueItem",
    "takeInterceptDraftRecovery", "handleInterceptDraftReadFailure", "reconcileRequestInterceptSelection", "reconcileResponseInterceptSelection"];
  if (names.some(name => interceptDraftCallers.includes(name))) {
    names = [...new Set([...names, ...["interceptQueueSpec", "interceptDraft", "keepInterceptDraft", "offerLostInterceptDrafts",
      "heldMessageName", "interceptDraftForReplay", "replayRequestSizeError"].filter(name => !(name in globals))])];
    if (globals.state) {
      globals.state.interceptDrafts ??= new Map();
      globals.state.interceptEditSending ??= new Set();
    }
  }
  // A row's cells: when it was, and what Sniper itself noted on it.
  // The Map gives a method the colour that HTTP gives it.
  if (names.includes("initializeTargetWorkspace") && !("methodTone" in globals)) names = [...new Set([...names, "methodTone"])];
  // An empty list asks whether the filter hides what is searched for.
  if (names.some(name => ["renderHistory", "historyEmptyMessage"].includes(name)) && !names.includes("hiddenExtensionOfSearch")) context.hiddenExtensionOfSearch ??= () => "";
  if (names.some(name => ["renderHistory", "historyEmptyMessage"].includes(name)) && !names.includes("countHiddenByFilter")) context.hiddenByFilterMessage ??= () => "";
  if (names.some(name => ["getHistoryTimeLabel", "renderWebsocketSessionTable", "renderFindingsVirtual", "renderOastCallbacks"].includes(name))) names = [...new Set([...names, "formatRowTime", "formatHeldTime"])];
  if (names.includes("renderHistoryCell")) {
    vm.runInContext(`${appSource.match(/^const HISTORY_OWN_NOTES = \[[^]*?^\];/m)[0]}\nglobalThis.HISTORY_OWN_NOTES = HISTORY_OWN_NOTES;`, context);
  }
  for (const name of names) {
    assert.match(name, /^[A-Za-z_$][\w$]*$/);
    const match = appSource.match(new RegExp(`^(?:async )?function ${name}\\([^]*?^\\}`, "m"));
    assert.ok(match, `Missing frontend function: ${name}`);
    vm.runInContext(match[0], context, { filename: `web/app.js:${name}` });
  }
  // Every Session table redraw redraws the sidebar and shows the page's view,
  // which these fixtures lack.
  for (const drawn of ["renderSessionSidebar", "renderSessionPageView"]) {
    if (names.includes("renderDashboard") && !(drawn in context)) context[drawn] = () => {};
  }
  return context;
}

// An on/off pill button (`setToggleButton`). `checked` is test shorthand for
// its pressed state, so fixtures read like the checkboxes these buttons replaced.
function toggleButton(on = false) {
  const classes = new Set(on ? ["active"] : []);
  const attributes = { "aria-pressed": String(on) };
  return {
    disabled: false, title: "", listeners: {},
    classList: {
      add: name => classes.add(name), remove: name => classes.delete(name), contains: name => classes.has(name),
      toggle(name, force = !classes.has(name)) { if (force) classes.add(name); else classes.delete(name); return force; },
    },
    getAttribute: name => attributes[name] ?? null,
    setAttribute(name, value) { attributes[name] = String(value); },
    addEventListener(name, callback) { this.listeners[name] = callback; },
    get checked() { return classes.has("active"); },
    set checked(value) { this.classList.toggle("active", Boolean(value)); attributes["aria-pressed"] = String(Boolean(value)); },
  };
}

module.exports = { appSource, loadFunctions, toggleButton };
