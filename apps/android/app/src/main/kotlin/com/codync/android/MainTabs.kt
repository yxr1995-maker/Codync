package com.codync.android

import androidx.compose.animation.AnimatedVisibility
import androidx.compose.animation.fadeIn
import androidx.compose.animation.fadeOut
import androidx.compose.animation.slideInVertically
import androidx.compose.animation.slideOutVertically
import androidx.compose.foundation.layout.Box
import androidx.compose.foundation.layout.WindowInsets
import androidx.compose.foundation.layout.asPaddingValues
import androidx.compose.foundation.layout.fillMaxSize
import androidx.compose.foundation.layout.navigationBars
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.background
import androidx.compose.foundation.layout.statusBarsPadding
import androidx.compose.foundation.layout.Arrangement
import androidx.compose.foundation.layout.Column
import androidx.compose.runtime.Composable
import androidx.compose.runtime.CompositionLocalProvider
import androidx.compose.runtime.LaunchedEffect
import androidx.compose.runtime.compositionLocalOf
import androidx.compose.runtime.getValue
import androidx.compose.runtime.key
import androidx.compose.runtime.remember
import androidx.compose.runtime.mutableStateMapOf
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.saveable.Saver
import androidx.compose.runtime.setValue
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.graphics.graphicsLayer
import androidx.compose.ui.input.pointer.PointerEventPass
import androidx.compose.ui.input.pointer.pointerInput
import androidx.compose.ui.platform.LocalContext
import androidx.compose.ui.zIndex
import androidx.compose.ui.semantics.clearAndSetSemantics
import androidx.compose.ui.unit.dp
import com.codync.android.core.Bot
import com.codync.android.core.BotDestination
import com.codync.android.core.ComputerSelection
import com.codync.android.core.NotificationDot
import com.codync.android.core.PluginNavSlot
import com.codync.android.core.highestDot
import com.codync.android.core.threadsDot
import com.codync.android.design.*

internal sealed interface AppTab {
    data object Bots : AppTab
    data object Threads : AppTab
    data object Workflows : AppTab
    data class Plugin(val computerId: String, val pluginId: String) : AppTab
    data object Settings : AppTab

    companion object {
        fun saver(): Saver<AppTab, String> = Saver(
            save = { value ->
                when (value) {
                    Bots -> "bots"
                    Threads -> "threads"
                    Workflows -> "workflows"
                    Settings -> "settings"
                    is Plugin -> "plugin:${value.computerId}:${value.pluginId}"
                }
            },
            restore = { raw ->
                when {
                    raw == "threads" -> Threads
                    raw == "workflows" -> Workflows
                    raw == "settings" -> Settings
                    raw.startsWith("plugin:") -> {
                        val parts = raw.split(":", limit = 3)
                        if (parts.size == 3 && parts[1].isNotEmpty() && parts[2].isNotEmpty()) {
                            Plugin(parts[1], parts[2])
                        } else Bots
                    }
                    else -> Bots
                }
            },
        )
    }
}

/**
 * The system tab bar over Bots, Threads, Workflows, active L4 plugin slots, and Settings, as iOS `RootView.tabs`:
 * every tab stays alive, the bar floats as glass over their content and hides while a conversation, a workflow step or a thread is open.
 */
@Composable internal fun MainTabs(app: AccountContext, states: List<AppState>, accounts: AccountStore, account: () -> Unit, manage: () -> Unit,
    newBot: (String) -> Unit, newGroup: (String) -> Unit, edit: (String, Bot) -> Unit, extensions: (String) -> Unit,
    tab: AppTab, onTab: (AppTab) -> Unit, covered: Boolean, status: () -> Unit, usage: () -> Unit, chat: @Composable (AppState) -> Unit) {
    val livePluginSlots = mainNavPluginSlots(states)
    var retainedSlot by remember { mutableStateOf<PluginNavSlot?>(null) }
    LaunchedEffect(tab, livePluginSlots) {
        if (tab is AppTab.Plugin) {
            livePluginSlots.firstOrNull { it.computerId == tab.computerId && it.pluginId == tab.pluginId }?.let {
                retainedSlot = it
            }
        } else {
            retainedSlot = null
        }
    }
    val visiblePluginSlots = remember(livePluginSlots, tab, retainedSlot) {
        if (tab is AppTab.Plugin &&
            livePluginSlots.none { it.computerId == tab.computerId && it.pluginId == tab.pluginId }
        ) {
            val stale = retainedSlot?.takeIf { it.computerId == tab.computerId && it.pluginId == tab.pluginId }
                ?: PluginNavSlot(
                    key = "plugin:${tab.computerId}:${tab.pluginId}",
                    computerId = tab.computerId,
                    pluginId = tab.pluginId,
                    bundleHash = "",
                    entry = "index.html",
                    title = tab.pluginId,
                    icon = "square.grid.2x2",
                )
            livePluginSlots + stale
        } else {
            livePluginSlots
        }
    }
    // The open chat, on whichever computer it lives (one at a time).
    val open = states.firstOrNull { it.selectedBot != null }
    val workflowDetail = tab == AppTab.Workflows && states.any { it.workflow?.id != null }
    // A thread chat open over the Threads tab.
    var thread by remember { mutableStateOf<ThreadsRoute?>(null) }
    val covering = open != null || workflowDetail || (tab == AppTab.Threads && thread != null)
    // Opening a bot (notification, widget, link) always lands on the Bots tab.
    if (open != null && tab != AppTab.Bots) onTab(AppTab.Bots)
    LaunchedEffect(tab) {
        if (tab != AppTab.Workflows || states.any { it.workflow != null }) return@LaunchedEffect
        val id = app.currentComputerId ?: states.firstOrNull()?.computer?.id ?: return@LaunchedEffect
        accounts.store(id)?.openWorkflows()
    }
    // The computers the Bots tab leaves out and each one's section order (the Bots tab loads it), which Threads follows too.
    val context = LocalContext.current
    var hidden by remember { mutableStateOf(RosterComputers.hidden(context)) }
    val sectionOrders = remember(app.contextId) { mutableStateMapOf<String, List<String>>() }
    val shownIds = ComputerSelection(states.map { it.computer.id }, hidden).shown
    // The Bots tab's layout and, with Group by computer off, how its computers' bots interleave: Threads follows them too.
    var byComputer by remember { mutableStateOf(BotListLayout.byComputer(context)) }
    var mergedOrder by remember(app.contextId) { mutableStateOf(MergedBotOrder.load(context, app.contextId)) }
    val threads = threadRoster(states.filter { it.computer.id in shownIds }, mergedOrder.takeUnless { byComputer }) { sectionOrders[SectionOrders.key(app.contextId, it)].orEmpty() }
    // A notification's thread, opened over the Threads tab once its computer has it (a cold launch syncs first): from
    // the list (its older threads too), else straight from that computer, which the tab's filter may hide.
    val linked = app.threadLink?.let { link ->
        val work = threads.firstOrNull { it.state.computer.id == link.computerId && it.bot.id == link.botId }?.bot?.work
            ?: states.firstOrNull { it.computer.id == link.computerId }?.bots?.firstOrNull { it.id == link.botId }?.work
        work?.firstOrNull { it.thread == link.threadId }?.let { ThreadRef(link.computerId, link.botId, it.id) }
    }
    LaunchedEffect(linked) {
        if (linked == null) return@LaunchedEffect
        thread = linked
        accounts.threadLinkOpened()
    }
    val filter = ComputerFilter(states, hidden, { hidden = it; RosterComputers.setHidden(context, it) },
        { for (state in states) if (state.computer.id in shownIds) accounts.store(state.computer.id)?.reconnect() }, manage)
    AnalyticsOnAppear(AnalyticsEvent.ScreenViewed(when (tab) {
        AppTab.Bots -> AnalyticsScreen.Bots
        AppTab.Threads -> AnalyticsScreen.AllWork
        AppTab.Workflows -> AnalyticsScreen.Workflows
        is AppTab.Plugin -> AnalyticsScreen.Plugin
        AppTab.Settings -> AnalyticsScreen.Settings
    }))
    val bottom = WindowInsets.navigationBars.asPaddingValues().calculateBottomPadding()
    val barSpace = bottom + 62.dp + 24.dp
    GlassStage(Modifier.fillMaxSize(), chrome = {
        // Access requests still waiting after their sheet closed: the code to check, until the computer answers.
        val tickets = app.access.values.sortedBy { it.requestId }
        AnimatedVisibility(tickets.isNotEmpty() && !covering, Modifier.align(Alignment.BottomCenter).padding(bottom = barSpace - 16.dp),
            enter = fadeIn(Motion.fade()) + slideInVertically(Motion.layoutOffset) { it }, exit = fadeOut(Motion.fade()) + slideOutVertically(Motion.layoutOffset) { it }) {
            Column(verticalArrangement = Arrangement.spacedBy(8.dp)) {
                for (ticket in tickets) key(ticket.computerId) {
                    AccessBanner(ticket, app.cloudComputers.firstOrNull { it.computerId == ticket.computerId }?.name ?: "Your computer",
                        cloud = app.cloudOf(ticket.computerId) != null) {
                        accounts.cancelAccess(ticket.computerId)
                    }
                }
            }
        }
        AnimatedVisibility(!covering, Modifier.align(Alignment.BottomCenter),
            enter = fadeIn(Motion.fade()) + slideInVertically(Motion.layoutOffset) { it / 2 },
            exit = fadeOut(Motion.fade()) + slideOutVertically(Motion.layoutOffset) { it / 2 }) {
            Box(contentAlignment = Alignment.BottomCenter) {
                ScrollEdge(Edge.Bottom, barSpace)
                // A dot, no count: the highest of the shown bots' chats, and of the threads the user started.
                val botsDot = states.filter { it.computer.id in shownIds }.flatMap { roster(it.bots) }.highestDot { it.dot }
                val threadDot = threadsDot(threads) { it.bot }
                val tabItems = buildList {
                    add(TabItem<AppTab>(AppTab.Bots, "Bots", "bot", tabDot(botsDot)))
                    add(TabItem(AppTab.Threads, "Threads", "checklist", tabDot(threadDot)))
                    add(TabItem(AppTab.Workflows, "Workflows", "workflow"))
                    for (slot in visiblePluginSlots) {
                        add(TabItem(AppTab.Plugin(slot.computerId, slot.pluginId), slot.title, resolvedPluginSymbol(slot.icon)))
                    }
                    add(TabItem(AppTab.Settings, "Settings", "gearshape"))
                }
                GlassTabBar(tab, tabItems, onTab, Modifier.padding(bottom = maxOf(bottom - 4.dp, 12.dp)))
            }
        }
    }) {
        TabLayer(tab == AppTab.Bots) {
            // A chat's entry names its computer and bot; it keeps its state while sliding away.
            var shown by remember { mutableStateOf<AppState?>(null) }
            if (open != null) shown = open
            // Under a conversation between bots, the chat it was opened from.
            val under = open?.let { chat -> chat.backTo?.let { chat.copy(selectedBot = it, backTo = null) } }
            NavStack(listOfNotNull(
                "roster",
                under?.let { "${it.computer.id}/${it.selectedBot}" },
                open?.let { "${it.computer.id}/${it.selectedBot}" } ?: REMOVED_CHAT.takeIf { app.removedChat },
            ), key = { it }, pop = {
                val back = open?.backTo
                if (back != null) accounts.store(open.computer.id)?.openBot(back)
                else if (open != null || app.removedChat) accounts.openBot(null)
            }) { entry ->
                when {
                    entry == "roster" -> BotListView(app, states, accounts, account, manage, newBot, newGroup, edit, extensions, barSpace,
                        hidden, filter.setHidden, sectionOrders, byComputer, { byComputer = it; BotListLayout.setByComputer(context, it) },
                        mergedOrder) { mergedOrder = it; MergedBotOrder.save(context, app.contextId, it) }
                    entry == REMOVED_CHAT -> RemovedComputer { accounts.openBot(null) }
                    else -> (states.firstOrNull { "${it.computer.id}/${it.selectedBot}" == entry }
                        ?: under?.takeIf { "${it.computer.id}/${it.selectedBot}" == entry } ?: shown)?.let { chat(it) }
                }
            }
        }
        TabLayer(tab == AppTab.Threads) { ThreadsView(app, account, threads, filter, accounts, barSpace, thread) { thread = it } }
        TabLayer(tab == AppTab.Workflows) {
            val shown = states.firstOrNull { it.workflow != null }
                ?: states.firstOrNull { it.computer.id == app.currentComputerId }
                ?: states.firstOrNull()
            val store = shown?.let { accounts.store(it.computer.id) }
            if (shown != null && store != null) WorkflowsView(app, account, shown, store, states, barSpace) { accounts.focusWorkflows(it) }
            else EmptyState("workflow", "No computer yet", Modifier.fillMaxSize().statusBarsPadding())
        }
        for (slot in visiblePluginSlots) key(slot.key) {
            TabLayer(tab == AppTab.Plugin(slot.computerId, slot.pluginId)) {
                val ownerState = states.firstOrNull { it.computer.id == slot.computerId }
                val ownerStore = accounts.store(slot.computerId)
                if (ownerState != null && ownerStore != null) {
                    PluginViewer(
                        slot = slot,
                        state = ownerState,
                        store = ownerStore,
                        barSpace = barSpace,
                        onOpenBot = { botId ->
                            accounts.openBot(BotDestination(app.contextId, slot.computerId, botId))
                        },
                        onBackToBots = { onTab(AppTab.Bots) },
                        onOpenPluginSettings = { extensions(slot.computerId) },
                    )
                } else {
                    Column(Modifier.fillMaxSize().background(Palette.background).statusBarsPadding()) {
                        EmptyState(
                            resolvedPluginSymbol(slot.icon),
                            "Plugin unavailable",
                            Modifier.fillMaxSize(),
                            message = "This computer is unavailable.",
                        )
                    }
                }
            }
        }
        TabLayer(tab == AppTab.Settings) { SettingsView(app, states, accounts, barSpace, status, usage) }
    }
}

private const val REMOVED_CHAT = "removed"

/** In place of a chat whose computer was removed meanwhile (iOS `ChatScreen`'s empty state). */
@Composable private fun RemovedComputer(back: () -> Unit) {
    Column(Modifier.fillMaxSize().background(Palette.background).statusBarsPadding()) {
        ScreenHeader(leading = { BackButton(back) })
        EmptyState("desktopcomputer.trianglebadge.exclamationmark", "This computer was removed", Modifier.fillMaxSize())
    }
}

/** Whether the tab a view is in shows: every tab stays composed, the hidden ones see-through ([TabLayer]). */
internal val LocalTabShown = compositionLocalOf { true }

/** One tab's content, which knows whether it shows ([LocalTabShown]). */
@Composable private fun TabLayer(selected: Boolean, content: @Composable () -> Unit) {
    Box(Modifier.fillMaxSize().tabLayer(selected)) { CompositionLocalProvider(LocalTabShown provides selected, content) }
}

/** One tab's content: visible and interactive only while selected; the other sits under it, deaf to touches. */
private fun Modifier.tabLayer(selected: Boolean): Modifier = zIndex(if (selected) 1f else 0f)
    .graphicsLayer { alpha = if (selected) 1f else 0f }
    .then(if (selected) Modifier else Modifier.clearAndSetSemantics {}.pointerInput(Unit) {
        awaitPointerEventScope { while (true) awaitPointerEvent(PointerEventPass.Initial).changes.forEach { it.consume() } }
    })

/** A tab's [dot] as the tab bar draws it, said in the user's language; none when all is seen. */
@Composable private fun tabDot(dot: NotificationDot?): TabDot? = dot?.let { TabDot(it.color, tr(it.label), it.accessibilityId) }
