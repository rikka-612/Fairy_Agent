package com.rikka.fairy.ui

import com.rikka.fairy.data.*
import org.junit.Assert.*
import org.junit.Test
import kotlinx.coroutines.flow.MutableStateFlow
import kotlinx.coroutines.runBlocking

class ShortSyncTest {
    private val running = ActiveShortTask("task", "a", "question", "running", "", null, null, startedMs = 12)
    private val saved = ShortTurn("question", "answer", "model", startedMs = 12)
    private val empty = ShortDetail("a", "title", emptyList(), false, false, 11)
    private val complete = empty.copy(turns = listOf(saved))
    private val open = ChatUiState(target = ChatTarget.Short("a"), activeShort = empty)
    private val pending = open.copy(
        pendingShortQuestion = "question", streamingShortId = "a",
        shortStream = StreamingState(active = true, statusHint = "Thinking...")
    )

    @Test fun reopenAndRecoverMissedCompletion() {
        val live = open.applyShortDetail(empty.copy(activeTask = running))
        assertTrue(live.shortBusy)
        assertTrue(live.activeStream.active)
        val done = live.applyShortDetail(complete)
        assertFalse(done.shortBusy)
        assertNull(done.liveTask)
        assertNull(done.pendingShortQuestion)
        assertEquals(complete, done.activeShort)
    }

    @Test fun savedTurnWinsOverTaskAndLateEvents() {
        val done = pending.applyShortDetail(complete.copy(activeTask = running))
        assertFalse(done.activeStream.active)
        assertNull(done.liveTask)
        assertSame(done, done.applyShortTask(running))
        assertSame(done, done.applyShortTask(running.copy(state = "done", answer = "answer")))
        assertSame(done, done.applyShortDetail(empty))
    }

    @Test fun donePushKeepsAnswerUntilSavedHistoryIsLoaded() {
        val ended = pending.applyShortTask(running.copy(state = "done", answer = "answer"))
        assertEquals("answer", ended.activeStream.text)
        assertFalse(ended.activeStream.active)
        val done = ended.applyShortDetail(complete)
        assertNull(done.streamingShortId)
        assertNull(done.pendingShortQuestion)
        assertEquals("", done.activeStream.text)
        assertEquals(1, done.activeShort!!.turns.size)
    }

    @Test fun emptySnapshotOnlyPreservesQuestionDuringAcceptance() {
        assertTrue(pending.applyShortDetail(empty, accepting = true).shortBusy)
        assertFalse(pending.applyShortDetail(empty).shortBusy)
        assertFalse(pending.applyShortDetail(complete, accepting = true).shortBusy)
        val live = pending.applyShortTask(running)
        assertFalse(live.applyShortDetail(empty, accepting = true).shortBusy)
    }

    @Test fun terminalTaskCannotKeepThinkingSummaryOrHideApproval() {
        for (status in listOf("failed", "stopped", "done")) {
            val task = running.copy(state = status, summary = "Thinking...")
            assertNotNull(task.terminalLabel)
            val result = pending.applyShortDetail(empty.copy(activeTask = task))
            assertFalse(result.activeStream.active)
            if (status != "done") assertEquals(status, result.liveTask?.state)
        }
        val approval = running.copy(state = "needsApproval")
        assertNull(approval.terminalLabel)
        assertTrue(open.applyShortTask(approval).shortBusy)
    }

    @Test fun oldConversationAndOlderTaskCannotOverwriteSelection() {
        val other = pending.copy(target = ChatTarget.Short("b"))
        assertSame(other, other.applyShortDetail(complete))
        assertSame(other, other.applyShortTask(running))
        val next = open.applyShortTask(running.copy(id = "new", startedMs = 13))
        assertSame(next, next.applyShortTask(running.copy(state = "done")))
        val completed = open.applyShortDetail(complete)
        assertTrue(completed.applyShortTask(running.copy(id = "again", startedMs = 14)).shortBusy)
    }

    @Test fun longRunningTaskSettlesWithoutAnyPush() = runBlocking {
        val ui = MutableStateFlow(open.copy(settings = AppSettings(token = "test")))
        var response = empty.copy(activeTask = running)
        var changes = 0
        val sync = ShortSync(ui, { _, _ -> Result.success(response) }, { false }, { changes++ })
        sync.onVisibility(true)
        // Simulate more than three minutes of polling, then lose the done event.
        repeat(160) { assertEquals(1500L, sync.poll()) }
        response = complete
        assertNull(sync.poll())
        assertFalse(ui.value.activeStream.active)
        assertEquals(listOf(saved), ui.value.activeShort?.turns)
        assertEquals(1, changes)
    }

    @Test fun failedFinalFetchRetriesAfterDoneAndStopsInBackground() = runBlocking {
        val done = running.copy(state = "done", answer = "answer")
        val ui = MutableStateFlow(open.copy(settings = AppSettings(token = "test")).applyShortTask(done))
        var calls = 0
        val sync = ShortSync(ui, { _, _ ->
            if (++calls == 1) Result.failure(java.io.IOException("offline")) else Result.success(complete)
        }, { false }, {})
        sync.onVisibility(true)
        assertEquals(3000L, sync.poll())
        assertEquals("answer", ui.value.activeStream.text)
        assertFalse(ui.value.activeStream.active)
        sync.onVisibility(false)
        assertNull(sync.poll())
        assertEquals(1, calls)
        sync.onVisibility(true)
        assertNull(sync.poll())
        assertEquals(complete, ui.value.activeShort)
        assertEquals("", ui.value.activeStream.text)
    }

    @Test fun lateFetchCannotRestartCompletedTask() = runBlocking {
        val ui = MutableStateFlow(open.copy(settings = AppSettings(token = "test")))
        lateinit var sync: ShortSync
        sync = ShortSync(ui, { _, _ ->
            sync.invalidate()
            ui.value = ui.value.applyShortTask(running.copy(state = "done", answer = "answer"))
            Result.success(empty.copy(activeTask = running))
        }, { false }, {})
        sync.onVisibility(true)
        assertNull(sync.poll())
        assertFalse(ui.value.shortBusy)
        assertEquals("answer", ui.value.activeStream.text)
    }
}
