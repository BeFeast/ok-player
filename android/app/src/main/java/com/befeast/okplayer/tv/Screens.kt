package com.befeast.okplayer.tv

import android.content.ActivityNotFoundException
import android.content.Context
import android.content.Intent
import android.net.Uri
import android.provider.Settings
import androidx.activity.compose.BackHandler
import androidx.compose.foundation.Image
import androidx.compose.foundation.background
import androidx.compose.foundation.border
import androidx.compose.foundation.layout.Arrangement
import androidx.compose.foundation.layout.Box
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.PaddingValues
import androidx.compose.foundation.layout.Row
import androidx.compose.foundation.layout.fillMaxHeight
import androidx.compose.foundation.layout.fillMaxSize
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.foundation.layout.height
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.layout.width
import androidx.compose.foundation.layout.widthIn
import androidx.compose.foundation.lazy.LazyColumn
import androidx.compose.foundation.lazy.itemsIndexed
import androidx.compose.foundation.lazy.rememberLazyListState
import androidx.compose.foundation.lazy.items
import androidx.compose.foundation.shape.RoundedCornerShape
import androidx.compose.foundation.text.BasicTextField
import androidx.compose.foundation.text.KeyboardActions
import androidx.compose.foundation.text.KeyboardOptions
import androidx.compose.runtime.Composable
import androidx.compose.runtime.DisposableEffect
import androidx.compose.runtime.LaunchedEffect
import androidx.compose.runtime.SideEffect
import androidx.compose.runtime.getValue
import androidx.compose.runtime.key
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.remember
import androidx.compose.runtime.setValue
import androidx.compose.runtime.withFrameNanos
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.focus.FocusDirection
import androidx.compose.ui.focus.FocusRequester
import androidx.compose.ui.focus.focusRequester
import androidx.compose.ui.focus.onFocusChanged
import androidx.compose.ui.graphics.Color
import androidx.compose.ui.graphics.SolidColor
import androidx.compose.ui.input.key.Key
import androidx.compose.ui.input.key.KeyEventType
import androidx.compose.ui.input.key.key
import androidx.compose.ui.input.key.onPreviewKeyEvent
import androidx.compose.ui.input.key.type
import androidx.compose.ui.platform.LocalContext
import androidx.compose.ui.platform.LocalFocusManager
import androidx.compose.ui.res.painterResource
import androidx.compose.ui.text.TextStyle
import androidx.compose.ui.text.font.FontFamily
import androidx.compose.ui.text.font.FontWeight
import androidx.compose.ui.text.input.ImeAction
import androidx.compose.ui.text.input.KeyboardType
import androidx.compose.ui.text.style.TextAlign
import androidx.compose.ui.text.style.TextOverflow
import androidx.compose.ui.unit.TextUnit
import androidx.compose.ui.unit.dp
import androidx.compose.ui.unit.sp
import androidx.compose.ui.window.Dialog
import androidx.compose.ui.window.DialogProperties
import androidx.tv.material3.ClickableSurfaceDefaults
import androidx.tv.material3.ExperimentalTvMaterial3Api
import androidx.tv.material3.LocalContentColor
import androidx.tv.material3.Surface
import androidx.tv.material3.Text
import kotlinx.coroutines.delay
import kotlinx.coroutines.launch

private val BODY = 18.sp
private val SMALL = 15.sp

@Composable
fun TvScreen(app: TvApp) {
    val session = app.session
    var phoneRemote by remember { mutableStateOf(false) }
    var signingOut by remember { mutableStateOf(false) }
    Column(
        Modifier.fillMaxSize().background(Palette.canvas).padding(horizontal = 48.dp, vertical = 27.dp),
        verticalArrangement = Arrangement.spacedBy(18.dp),
    ) {
        Row(verticalAlignment = Alignment.CenterVertically, horizontalArrangement = Arrangement.spacedBy(12.dp)) {
            Image(painterResource(R.drawable.mark), null, Modifier.height(36.dp))
            Label("OK Player", size = 22.sp, bold = true)
            Box(Modifier.weight(1f))
            // The page has its own way out, and its switch must get the focus.
            if (!phoneRemote) {
                session.user?.let { Label(it, Palette.textMuted) }
                Action("Phone remote") { phoneRemote = true }
                if (session.user != null) {
                    Action("Refresh") { app.scope.launch { session.refresh() } }
                    Action("Sign out") { signingOut = true }
                }
            }
        }
        session.warning?.let { Label(it, Palette.warning, SMALL) }
        when {
            phoneRemote -> PhoneRemoteScreen(app.remote, app.stage) { phoneRemote = false }
            session.user != null -> LibraryScreen(app)
            else -> SignInScreen(app)
        }
    }
    if (signingOut) {
        Sheet({ signingOut = false }) {
            Label("Sign out of Jellyfin?", size = 28.sp, bold = true)
            Label("This removes the saved account from this TV.", Palette.textMuted)
            Row(horizontalArrangement = Arrangement.spacedBy(16.dp)) {
                Action("Cancel", focused = true) { signingOut = false }
                Action("Sign out") {
                    signingOut = false
                    app.scope.launch { session.signOut() }
                }
            }
        }
    }
    // While a phone's choice is looked up, the film left behind is not on the screen.
    val shown = session.presentation.takeIf { session.phase != Phase.AWAY }
    if (shown != null) {
        // A question left open would stay above the video.
        SideEffect { signingOut = false }
        key(shown) { VideoScreen(app, shown) }
    }
    // Last, and again for every video, so that its window is the topmost one.
    app.remote.pairing?.let { pairing ->
        key(shown, pairing.id) { PairingScreen(pairing, app.remote::cancelPairing) }
    }
}

@Composable
private fun VideoScreen(app: TvApp, shown: Presentation) {
    val session = app.session
    val failure = session.failure
    val close = { session.closeVideo(shown) }
    if (failure != null) {
        Sheet(close) {
            Label(shown.item.title, size = 28.sp, bold = true)
            Label(session.refusal ?: failure.message, Palette.textMuted, lines = 3)
            Row(horizontalArrangement = Arrangement.spacedBy(16.dp)) {
                Action("Try again", focused = true) { session.tryAgain(shown) }
                Action("Back to library", onClick = close)
            }
        }
        return
    }
    val context = LocalContext.current
    val window = remember { VideoWindow(context, shown.item.title, close) }
    val player = app.video.player
    val showing = session.phase == Phase.SHOWING
    val awake = session.awake
    SideEffect { window.update(player, showing, awake) }
    DisposableEffect(window) {
        window.show()
        onDispose(window::dismiss)
    }
}

/** The code over everything, to be read from a sofa. */
@Composable
private fun PairingScreen(pairing: Pairing, cancel: () -> Unit) {
    Sheet(cancel, Color.Black) {
        // Plain text on purpose: the phone chose this name.
        Label("“${pairing.client}” wants to control OK Player", Color.White, 28.sp, lines = 2)
        Label(
            "${pairing.code.take(3)} ${pairing.code.drop(3)}", Color.White, 120.sp, bold = true,
            family = FontFamily.Monospace,
        )
        Label("Enter this code on the phone.", Color.White, 22.sp)
        Action("Cancel", focused = true, onClick = cancel)
    }
}

/** A window over the whole screen. It takes the focus and Back. */
@Composable
private fun Sheet(close: () -> Unit, color: Color = Palette.canvas, content: @Composable () -> Unit) {
    Dialog(close, DialogProperties(usePlatformDefaultWidth = false, decorFitsSystemWindows = false)) {
        Column(
            Modifier.fillMaxSize().background(color).padding(48.dp),
            verticalArrangement = Arrangement.spacedBy(28.dp, Alignment.CenterVertically),
            horizontalAlignment = Alignment.CenterHorizontally,
        ) { content() }
    }
}

@Composable
private fun SignInScreen(app: TvApp) {
    val session = app.session
    val code = session.code
    val status = session.status
    fun run(block: suspend () -> Unit) {
        app.scope.launch { block() }
    }
    Column(
        Modifier.fillMaxSize(),
        verticalArrangement = Arrangement.spacedBy(20.dp, Alignment.CenterVertically),
        horizontalAlignment = Alignment.CenterHorizontally,
    ) {
        if (code != null) {
            Label("Quick Connect", size = 28.sp, bold = true)
            Label(code, Palette.focus, 72.sp, bold = true, family = FontFamily.Monospace)
            Label("In Jellyfin, open your profile and enter this code under Quick Connect.")
            Action("Cancel", focused = true) { run(session::signOut) }
        } else if (status != null) {
            Label(status, size = 22.sp)
        } else {
            Label("Connect to Jellyfin", size = 28.sp, bold = true)
            session.error?.let { Label(it, Palette.warning, lines = 3) }
            if (session.saved) {
                Action("Try again", focused = true) { run(session::retry) }
                Action("Forget this account") { run(session::signOut) }
            } else {
                AddressField(session.address) { session.address = it }
                if (session.address.trim().startsWith("http://", ignoreCase = true)) {
                    Toggle("Allow unencrypted Quick Connect on this LAN for this session", session.allowHttp) {
                        session.allowHttp = !session.allowHttp
                    }
                }
                Action("Quick Connect") { if (session.address.isNotBlank()) run(session::pair) }
            }
        }
    }
}

@Composable
private fun AddressField(value: String, change: (String) -> Unit) {
    val focus = LocalFocusManager.current
    val first = remember { FocusRequester() }
    var focused by remember { mutableStateOf(false) }
    LaunchedEffect(Unit) { first.requestFocus() }
    BasicTextField(
        value, change,
        Modifier.widthIn(max = 640.dp).fillMaxWidth().focusRequester(first).onFocusChanged { focused = it.isFocused }
            // The TV remote moves on; a text field would keep Up and Down to itself.
            .onPreviewKeyEvent {
                val way = when (it.key) {
                    Key.DirectionDown -> FocusDirection.Down
                    Key.DirectionUp -> FocusDirection.Up
                    else -> null
                }
                if (way != null && it.type == KeyEventType.KeyDown) focus.moveFocus(way)
                way != null
            },
        singleLine = true,
        textStyle = TextStyle(Palette.text, 22.sp),
        cursorBrush = SolidColor(Palette.focus),
        keyboardOptions = KeyboardOptions(
            autoCorrectEnabled = false, keyboardType = KeyboardType.Uri, imeAction = ImeAction.Done,
        ),
        keyboardActions = KeyboardActions(onDone = {
            defaultKeyboardAction(ImeAction.Done)
            focus.moveFocus(FocusDirection.Down)
        }),
        decorationBox = { field ->
            Box(
                Modifier.background(Palette.surface, SHAPE)
                    .border(2.dp, if (focused) Palette.focus else Palette.border, SHAPE).padding(16.dp),
            ) {
                if (value.isEmpty()) Label("Server address, for example https://media.example.com", Palette.textMuted)
                field()
            }
        },
    )
}

@Composable
private fun LibraryScreen(app: TvApp) {
    val session = app.session
    val here = session.path.lastOrNull()?.id
    // Where the focus goes once the folder has loaded: an id, or the first row for "".
    var target by remember { mutableStateOf<String?>("") }
    val focus = remember { FocusRequester() }
    val libraryFocus = remember { FocusRequester() }
    val listState = key(here) { rememberLazyListState() }
    val reread = session.rereadFocus
    val wantedRow = reread ?: target
    fun open(path: List<Item>, focusOn: String? = "") {
        target = focusOn
        app.scope.launch { session.open(path) }
    }
    val back = { open(session.path.dropLast(1), here) }
    BackHandler(session.path.size > 1) { back() }
    LaunchedEffect(session.entries, session.status, wantedRow) {
        if (wantedRow == null || session.status != null) return@LaunchedEffect
        if (session.entries.isEmpty() && reread == null) return@LaunchedEffect
        if (reread != null && session.entries.isNotEmpty()) {
            val index = session.entries.indexOfFirst { it.id == reread }
            if (index >= 0 && listState.layoutInfo.visibleItemsInfo.none { it.key == reread }) {
                listState.scrollToItem(index)
            }
        }
        // The rows exist only after the next frame.
        withFrameNanos {}
        withFrameNanos {}
        if (session.entries.isEmpty()) runCatching { libraryFocus.requestFocus() }
        else runCatching { focus.requestFocus() }
        if (reread != null) session.clearRereadFocus()
        target = null
    }
    Row(Modifier.fillMaxSize(), horizontalArrangement = Arrangement.spacedBy(32.dp)) {
        LazyColumn(Modifier.width(260.dp).fillMaxHeight(), verticalArrangement = Arrangement.spacedBy(8.dp)) {
            items(session.libraries, Item::id) { library ->
                val selected = session.path.firstOrNull()?.id == library.id
                Line(
                    selected,
                    modifier = if (selected) Modifier.focusRequester(libraryFocus) else Modifier,
                    onClick = { open(listOf(library)) },
                ) { Label(library.title, LocalContentColor.current) }
            }
        }
        Column(Modifier.weight(1f), verticalArrangement = Arrangement.spacedBy(12.dp)) {
            Label(session.path.joinToString(" › ", transform = Item::title), size = 24.sp, bold = true)
            val error = session.error
            val status = session.status
            if (error != null) {
                Label(error, Palette.warning, lines = 3)
                Action("Try again") { app.scope.launch { session.refresh() } }
            } else if (status != null) {
                Label(status, Palette.textMuted)
            } else if (session.entries.isEmpty()) {
                Label(
                    if (session.libraries.isEmpty()) "No visible libraries for this account."
                    else "No visible items here.",
                )
            }
            session.folderStatus?.let { Label(it, Palette.textMuted) }
            key(here) {
                LazyColumn(
                    Modifier.fillMaxSize(), verticalArrangement = Arrangement.spacedBy(8.dp),
                    contentPadding = PaddingValues(bottom = 24.dp), state = listState,
                ) {
                    val wanted = session.entries.indexOfFirst { it.id == wantedRow }.coerceAtLeast(0)
                    itemsIndexed(session.entries, { _, item -> item.id }) { index, item ->
                        Line(
                            modifier = (if (index == wanted) Modifier.focusRequester(focus) else Modifier)
                                .onFocusChanged {
                                    if (it.isFocused) session.focusedRow = item.id
                                    else if (session.focusedRow == item.id) session.focusedRow = null
                                },
                            onClick = { if (item.folder) open(session.path + item) else session.play(item) },
                        ) { Entry(item) }
                    }
                    val offset = session.nextOffset
                    if (offset != null) item {
                        Action("Load more") {
                            // The button goes away while it loads.
                            target = session.entries.lastOrNull()?.id
                            app.scope.launch { session.open(session.path, offset) }
                        }
                    }
                }
            }
        }
    }
}

@Composable
private fun Entry(item: Item) {
    val muted = LocalContentColor.current.copy(alpha = 0.7f)
    Row(verticalAlignment = Alignment.CenterVertically, horizontalArrangement = Arrangement.spacedBy(16.dp)) {
        Label(if (item.folder) "›" else if (item.video != null) "▶" else "–", LocalContentColor.current)
        Column(Modifier.weight(1f)) {
            Label(item.title, LocalContentColor.current)
            item.video?.episodeLabel?.let { Label(it, muted, SMALL) }
        }
        Label(listOfNotNull(item.video?.year?.toString(), item.kind).joinToString(" · "), muted, SMALL)
    }
}

@Composable
private fun PhoneRemoteScreen(remote: PhoneRemote, stage: Stage, close: () -> Unit) {
    val context = LocalContext.current
    // The user gives it elsewhere, so it is asked again and again.
    var canOpen by remember { mutableStateOf(stage.canOpen) }
    var noSettings by remember { mutableStateOf(false) }
    LaunchedEffect(Unit) {
        while (true) {
            canOpen = stage.canOpen
            delay(1_000)
        }
    }
    BackHandler(onBack = close)
    Column(Modifier.fillMaxSize(), verticalArrangement = Arrangement.spacedBy(16.dp)) {
        Toggle("Phone remote", remote.enabled, focused = true) { remote.setOn(!remote.enabled) }
        Label(remoteStatus(remote), Palette.textMuted, lines = 4)
        if (remote.enabled && !canOpen) {
            Label(
                "This TV does not let OK Player open by itself. Until you allow it to display over other apps, " +
                    "open OK Player here before you use the phone.",
                Palette.warning, lines = 3,
            )
            if (noSettings) {
                Label("This TV has no settings screen for that permission.", Palette.warning)
            } else {
                Action("Allow in Settings") { noSettings = !openOverlaySettings(context) }
            }
        }
        if (remote.phones.isNotEmpty()) Label("Paired phones", size = 22.sp, bold = true)
        LazyColumn(Modifier.weight(1f, fill = false), verticalArrangement = Arrangement.spacedBy(8.dp)) {
            items(remote.phones, Phone::id) { phone ->
                Row(
                    Modifier.fillMaxWidth(), Arrangement.spacedBy(16.dp), Alignment.CenterVertically,
                ) {
                    Label(phone.name, modifier = Modifier.width(420.dp))
                    Action("Remove") { remote.remove(phone) }
                }
            }
        }
        Action("Done", onClick = close)
    }
}

private fun openOverlaySettings(context: Context): Boolean = try {
    context.startActivity(
        Intent(Settings.ACTION_MANAGE_OVERLAY_PERMISSION, Uri.parse("package:${context.packageName}")),
    )
    true
} catch (_: ActivityNotFoundException) {
    false
}

private fun remoteStatus(remote: PhoneRemote): String {
    val service = remote.service
    val problem = remote.problem
    return when {
        problem != null -> problem
        !remote.enabled -> "Choose films and episodes in OK Player Remote on your iPhone and play them here. " +
            "Turn it on only in a network you trust."
        service == null -> "Starting…"
        else -> {
            val at = if (service.addresses.isEmpty()) "This TV has no address on a private network."
            else "Address: ${service.addresses.joinToString()}."
            val name = remote.announcedAs
            if (name != null) "On, also while OK Player is closed. Your iPhone finds it as “$name”. $at"
            else "On, also while OK Player is closed. If the iPhone does not find it, enter the address there. $at"
        }
    }
}

// Pieces

private val SHAPE = RoundedCornerShape(8.dp)

@Composable
private fun Label(
    text: String, color: Color = Palette.text, size: TextUnit = BODY, bold: Boolean = false, lines: Int = 1,
    family: FontFamily? = null, modifier: Modifier = Modifier,
) = Text(
    text, modifier, color, size, fontWeight = if (bold) FontWeight.SemiBold else null, fontFamily = family,
    textAlign = TextAlign.Start, maxLines = lines, overflow = TextOverflow.Ellipsis,
)

@OptIn(ExperimentalTvMaterial3Api::class)
@Composable
private fun Pressable(modifier: Modifier, color: Color, onClick: () -> Unit, content: @Composable () -> Unit) = Surface(
    onClick, modifier, shape = ClickableSurfaceDefaults.shape(SHAPE),
    // A larger row would be cut off at the edge of its list.
    scale = ClickableSurfaceDefaults.scale(focusedScale = 1f),
    colors = ClickableSurfaceDefaults.colors(
        containerColor = color, contentColor = Palette.text,
        // The focus must be plain from a sofa.
        focusedContainerColor = Palette.focus, focusedContentColor = Palette.canvas,
        pressedContainerColor = Palette.focus, pressedContentColor = Palette.canvas,
    ),
) { content() }

@Composable
private fun Action(text: String, focused: Boolean = false, onClick: () -> Unit) {
    val first = remember { FocusRequester() }
    if (focused) LaunchedEffect(Unit) { first.requestFocus() }
    Pressable(Modifier.focusRequester(first), Palette.surfaceRaised, onClick) {
        Label(text, LocalContentColor.current, modifier = Modifier.padding(horizontal = 18.dp, vertical = 10.dp))
    }
}

@Composable
private fun Toggle(text: String, on: Boolean, focused: Boolean = false, onClick: () -> Unit) =
    Action("$text: ${if (on) "On" else "Off"}", focused, onClick)

@Composable
private fun Line(
    selected: Boolean = false, modifier: Modifier = Modifier, onClick: () -> Unit, content: @Composable () -> Unit,
) = Pressable(modifier.fillMaxWidth(), if (selected) Palette.selected else Palette.surface, onClick) {
    Box(Modifier.padding(horizontal = 18.dp, vertical = 13.dp)) { content() }
}
