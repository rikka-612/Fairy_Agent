package com.rikka.fairy.ui

import android.Manifest
import android.content.pm.PackageManager
import android.graphics.Bitmap
import androidx.activity.compose.rememberLauncherForActivityResult
import androidx.activity.result.PickVisualMediaRequest
import androidx.activity.result.contract.ActivityResultContracts
import androidx.compose.animation.AnimatedContent
import androidx.compose.animation.AnimatedVisibility
import androidx.compose.animation.animateColorAsState
import androidx.compose.animation.animateContentSize
import androidx.compose.animation.core.Animatable
import androidx.compose.animation.core.FastOutSlowInEasing
import androidx.compose.animation.core.LinearEasing
import androidx.compose.animation.core.RepeatMode
import androidx.compose.animation.core.Spring
import androidx.compose.animation.core.animateDpAsState
import androidx.compose.animation.core.animateFloat
import androidx.compose.animation.core.animateFloatAsState
import androidx.compose.animation.core.infiniteRepeatable
import androidx.compose.animation.core.rememberInfiniteTransition
import androidx.compose.animation.core.spring
import androidx.compose.animation.core.tween
import androidx.compose.animation.expandVertically
import androidx.compose.animation.fadeIn
import androidx.compose.animation.fadeOut
import androidx.compose.animation.shrinkVertically
import androidx.compose.animation.togetherWith
import androidx.compose.foundation.ExperimentalFoundationApi
import androidx.compose.foundation.Image
import androidx.compose.foundation.background
import androidx.compose.foundation.border
import androidx.compose.foundation.clickable
import androidx.compose.foundation.combinedClickable
import androidx.compose.foundation.gestures.detectTapGestures
import androidx.compose.foundation.interaction.MutableInteractionSource
import androidx.compose.foundation.layout.Arrangement
import androidx.compose.foundation.layout.Box
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.PaddingValues
import androidx.compose.foundation.layout.Row
import androidx.compose.foundation.layout.Spacer
import androidx.compose.foundation.layout.fillMaxHeight
import androidx.compose.foundation.layout.fillMaxSize
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.foundation.layout.height
import androidx.compose.foundation.layout.heightIn
import androidx.compose.foundation.layout.imePadding
import androidx.compose.foundation.layout.navigationBarsPadding
import androidx.compose.foundation.layout.offset
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.layout.size
import androidx.compose.foundation.layout.statusBarsPadding
import androidx.compose.foundation.layout.width
import androidx.compose.foundation.layout.widthIn
import androidx.compose.foundation.lazy.LazyColumn
import androidx.compose.foundation.lazy.LazyRow
import androidx.compose.foundation.lazy.items
import androidx.compose.foundation.lazy.rememberLazyListState
import androidx.compose.foundation.rememberScrollState
import androidx.compose.foundation.shape.CircleShape
import androidx.compose.foundation.shape.RoundedCornerShape
import androidx.compose.foundation.text.BasicTextField
import androidx.compose.foundation.text.selection.SelectionContainer
import androidx.compose.foundation.verticalScroll
import androidx.compose.material.icons.Icons
import androidx.compose.material.icons.outlined.ContentCopy
import androidx.compose.material.icons.outlined.Description
import androidx.compose.material.icons.outlined.Image
import androidx.compose.material.icons.outlined.PhotoCamera
import androidx.compose.material.icons.outlined.Reply
import androidx.compose.material.icons.outlined.SelectAll
import androidx.compose.material.icons.outlined.Settings
import androidx.compose.material.icons.rounded.Add
import androidx.compose.material.icons.rounded.ArrowUpward
import androidx.compose.material.icons.rounded.Check
import androidx.compose.material.icons.rounded.Close
import androidx.compose.material.icons.rounded.ExpandLess
import androidx.compose.material.icons.rounded.ExpandMore
import androidx.compose.material.icons.rounded.GraphicEq
import androidx.compose.material.icons.rounded.KeyboardArrowDown
import androidx.compose.material.icons.rounded.KeyboardArrowUp
import androidx.compose.material.icons.rounded.Menu
import androidx.compose.material.icons.rounded.Mic
import androidx.compose.material.icons.rounded.Search
import androidx.compose.material.icons.rounded.Stop
import androidx.compose.material3.AlertDialog
import androidx.compose.material3.CircularProgressIndicator
import androidx.compose.material3.DrawerValue
import androidx.compose.material3.Icon
import androidx.compose.material3.IconButton
import androidx.compose.material3.MaterialTheme
import androidx.compose.material3.ModalDrawerSheet
import androidx.compose.material3.ModalNavigationDrawer
import androidx.compose.material3.Scaffold
import androidx.compose.material3.SnackbarHost
import androidx.compose.material3.SnackbarHostState
import androidx.compose.material3.Text
import androidx.compose.material3.TextButton
import androidx.compose.material3.rememberDrawerState
import androidx.compose.runtime.Composable
import androidx.compose.runtime.LaunchedEffect
import androidx.compose.runtime.collectAsState
import androidx.compose.runtime.derivedStateOf
import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableStateMapOf
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.produceState
import androidx.compose.runtime.remember
import androidx.compose.runtime.rememberCoroutineScope
import androidx.compose.runtime.setValue
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.draw.alpha
import androidx.compose.ui.draw.blur
import androidx.compose.ui.draw.clip
import androidx.compose.ui.draw.rotate
import androidx.compose.ui.draw.scale
import androidx.compose.ui.draw.shadow
import androidx.compose.ui.graphics.Brush
import androidx.compose.ui.graphics.Color
import androidx.compose.ui.graphics.graphicsLayer
import androidx.compose.ui.graphics.SolidColor
import androidx.compose.ui.graphics.asImageBitmap
import androidx.compose.ui.hapticfeedback.HapticFeedbackType
import androidx.compose.ui.input.pointer.pointerInput
import androidx.compose.ui.layout.ContentScale
import androidx.compose.ui.platform.LocalClipboardManager
import androidx.compose.ui.platform.LocalContext
import androidx.compose.ui.platform.LocalFocusManager
import androidx.compose.ui.platform.LocalHapticFeedback
import androidx.compose.ui.text.AnnotatedString
import androidx.compose.ui.text.font.FontFamily
import androidx.compose.ui.text.font.FontWeight
import androidx.compose.ui.text.style.TextAlign
import androidx.compose.ui.text.style.TextOverflow
import androidx.compose.ui.unit.dp
import androidx.compose.ui.unit.sp
import androidx.core.content.ContextCompat
import androidx.core.content.FileProvider
import com.rikka.fairy.data.ActiveShortTask
import com.rikka.fairy.data.AttachedFile
import com.rikka.fairy.data.ChatTarget
import com.rikka.fairy.data.DeliveryStore
import com.rikka.fairy.data.FairyMessage
import com.rikka.fairy.data.MobileDelivery
import com.rikka.fairy.data.ModelState
import com.rikka.fairy.data.ShortSummary
import com.rikka.fairy.data.ShortTurn
import com.rikka.fairy.data.StreamingState
import com.rikka.fairy.data.TaskMessage
import com.rikka.fairy.data.TaskStep
import com.rikka.fairy.ui.theme.LocalFairyPalette
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.coroutineScope
import kotlinx.coroutines.launch
import kotlinx.coroutines.withContext
import java.io.File
import java.util.Calendar
import kotlin.math.PI
import kotlin.math.sin

@Composable
fun ChatScreen(viewModel: ChatViewModel) {
    val ui by viewModel.ui.collectAsState()
    val voiceAmp by viewModel.voiceAmplitude.collectAsState()
    val palette = LocalFairyPalette.current
    val drawerState = rememberDrawerState(DrawerValue.Closed)
    val scope = rememberCoroutineScope()
    val snackbarHostState = remember { SnackbarHostState() }
    val haptic = LocalHapticFeedback.current
    val context = LocalContext.current
    val focusManager = LocalFocusManager.current
    val clipboard = LocalClipboardManager.current

    var deleteCandidate by remember { mutableStateOf<ShortSummary?>(null) }
    var messageActionTarget by remember { mutableStateOf<Triple<FairyMessage?, Boolean, String>?>(null) }
    var selectTextModal by remember { mutableStateOf<String?>(null) }
    var modelMenuOpen by remember { mutableStateOf(false) }
    var attachMenuOpen by remember { mutableStateOf(false) }
    var pendingCameraUri by remember { mutableStateOf<android.net.Uri?>(null) }
    var searchCursor by remember { mutableStateOf(0) }

    val searchMatchPositions = remember(ui.target, ui.fairyMessages, ui.activeShort, ui.inChatSearchQuery) {
        computeInChatMatchIndices(ui)
    }
    LaunchedEffect(ui.inChatSearchQuery, ui.target) {
        searchCursor = 0
    }
    val safeCursor = if (searchMatchPositions.isEmpty()) 0 else searchCursor.coerceIn(0, searchMatchPositions.lastIndex)
    val focusedSearchItemIndex = searchMatchPositions.getOrNull(safeCursor)

    val photoPicker = rememberLauncherForActivityResult(
        contract = ActivityResultContracts.PickVisualMedia()
    ) { uri ->
        if (uri != null) {
            viewModel.attachImageUri(uri)
        }
    }

    val filePicker = rememberLauncherForActivityResult(
        contract = ActivityResultContracts.OpenDocument()
    ) { uri ->
        if (uri != null) {
            viewModel.attachFileUri(uri)
        }
    }

    val cameraLauncher = rememberLauncherForActivityResult(
        contract = ActivityResultContracts.TakePicture()
    ) { success ->
        if (success) {
            pendingCameraUri?.let { viewModel.attachImageUri(it) }
        }
    }

    fun launchCameraNow() {
        val dir = File(context.cacheDir, "camera").apply { mkdirs() }
        val file = File(dir, "capture_${System.currentTimeMillis()}.jpg")
        val uri = FileProvider.getUriForFile(context, "${context.packageName}.fileprovider", file)
        pendingCameraUri = uri
        cameraLauncher.launch(uri)
    }

    val cameraPermLauncher = rememberLauncherForActivityResult(
        contract = ActivityResultContracts.RequestPermission()
    ) { granted ->
        if (granted) launchCameraNow()
    }

    val micPermLauncher = rememberLauncherForActivityResult(
        contract = ActivityResultContracts.RequestPermission()
    ) { granted ->
        if (granted) {
            haptic.performHapticFeedback(HapticFeedbackType.LongPress)
            viewModel.startVoiceRecording()
        }
    }

    LaunchedEffect(ui.toast) {
        ui.toast?.let { msg ->
            snackbarHostState.showSnackbar(msg)
            viewModel.clearToast()
        }
    }

    Box(modifier = Modifier.fillMaxSize()) {
    ModalNavigationDrawer(
        drawerState = drawerState,
        modifier = if (messageActionTarget != null) Modifier.blur(12.dp) else Modifier,
        drawerContent = {
            FairyDrawerContent(
                ui = ui,
                onSelectFairy = {
                    viewModel.selectFairy()
                    scope.launch { drawerState.close() }
                },
                onSelectShort = { summary ->
                    viewModel.selectShort(summary)
                    scope.launch { drawerState.close() }
                },
                onCreateShort = {
                    haptic.performHapticFeedback(HapticFeedbackType.TextHandleMove)
                    viewModel.createNewShort()
                    scope.launch { drawerState.close() }
                },
                onSearchQueryChange = viewModel::updateDrawerSearchQuery,
                onLongPressShort = { summary ->
                    haptic.performHapticFeedback(HapticFeedbackType.LongPress)
                    deleteCandidate = summary
                },
                onOpenSettings = {
                    scope.launch { drawerState.close() }
                    viewModel.setShowSettings(true)
                }
            )
        }
    ) {
        Scaffold(
            containerColor = palette.canvas,
            snackbarHost = { SnackbarHost(snackbarHostState) }
        ) { innerPadding ->
            Column(
                modifier = Modifier
                    .fillMaxSize()
                    .padding(bottom = innerPadding.calculateBottomPadding())
                    .imePadding()
            ) {
                // Main chat canvas: tap anywhere clears SelectionContainer selection & closes popovers
                Box(
                    modifier = Modifier
                        .weight(1f)
                        .fillMaxWidth()
                        .pointerInput(Unit) {
                            detectTapGestures(onTap = {
                                focusManager.clearFocus()
                                modelMenuOpen = false
                                attachMenuOpen = false
                            })
                        }
                ) {
                    AnimatedContent(
                        targetState = ui.target,
                        contentKey = { if (it is ChatTarget.Short) "short:${it.id}" else "fairy" },
                        transitionSpec = {
                            fadeIn(tween(200, easing = FastOutSlowInEasing)) togetherWith
                                fadeOut(tween(130))
                        },
                        label = "chatTargetSwitch"
                    ) { target ->
                        when (target) {
                            is ChatTarget.Fairy -> {
                                FairyMessageList(
                                    messages = ui.fairyMessages,
                                    hasMore = ui.fairyHasMore,
                                    isLoadingOlder = ui.isLoadingOlder,
                                    stream = ui.fairyStream,
                                    deliveries = ui.deliveries.filter { it.target == "main" },
                                    onSaveDelivery = viewModel::saveDelivery,
                                    onOpenDelivery = viewModel::openDelivery,
                                    onShareDelivery = viewModel::shareDelivery,
                                    searchQuery = ui.inChatSearchQuery,
                                    focusedSearchIndex = focusedSearchItemIndex,
                                    scrollToBottomTick = ui.scrollToBottomTick,
                                    onLoadOlder = viewModel::loadOlderFairyMessages,
                                    onLongPressMessage = { msg ->
                                        haptic.performHapticFeedback(HapticFeedbackType.LongPress)
                                        messageActionTarget = Triple(msg, msg.role == "user", msg.text)
                                    }
                                )
                            }
                            is ChatTarget.Short -> {
                                ShortMessageList(
                                    turns = ui.activeShort?.turns.orEmpty(),
                                    pendingQuestion = ui.pendingShortQuestion,
                                    stream = if (ui.streamingShortId == target.id) ui.shortStream else StreamingState(),
                                    liveTask = ui.liveTask?.takeIf { it.convId == target.id },
                                    deliveries = ui.deliveries.filter { it.target == "short:${target.id}" },
                                    onSaveDelivery = viewModel::saveDelivery,
                                    onOpenDelivery = viewModel::openDelivery,
                                    onShareDelivery = viewModel::shareDelivery,
                                    title = target.title,
                                    searchQuery = ui.inChatSearchQuery,
                                    focusedSearchIndex = focusedSearchItemIndex,
                                    scrollToBottomTick = ui.scrollToBottomTick,
                                    onLongPressText = { isUser, text ->
                                        haptic.performHapticFeedback(HapticFeedbackType.LongPress)
                                        messageActionTarget = Triple(null, isUser, text)
                                    }
                                )
                            }
                        }
                    }

                    // Smooth top gradient dissolve + floating header + collapsible in-chat search bar
                    Column(
                        modifier = Modifier
                            .align(Alignment.TopCenter)
                            .fillMaxWidth()
                    ) {
                        Box(
                            modifier = Modifier
                                .fillMaxWidth()
                                .background(
                                    Brush.verticalGradient(
                                        0.0f to palette.canvas,
                                        0.62f to palette.canvas.copy(alpha = 0.94f),
                                        1.0f to Color.Transparent
                                    )
                                )
                                .statusBarsPadding()
                                .padding(bottom = 18.dp)
                        ) {
                            Row(
                                modifier = Modifier
                                    .fillMaxWidth()
                                    .height(52.dp)
                                    .padding(horizontal = 6.dp),
                                verticalAlignment = Alignment.CenterVertically
                            ) {
                                IconButton(onClick = { scope.launch { drawerState.open() } }) {
                                    Icon(
                                        imageVector = Icons.Rounded.Menu,
                                        contentDescription = "Menu",
                                        tint = palette.ink
                                    )
                                }

                                Row(
                                    modifier = Modifier.weight(1f),
                                    verticalAlignment = Alignment.CenterVertically,
                                    horizontalArrangement = Arrangement.Center
                                ) {
                                    if (ui.target is ChatTarget.Fairy) {
                                        FairyEye(
                                            size = 22.dp,
                                            thinking = ui.fairyStream.active,
                                            still = !ui.fairyStream.active
                                        )
                                        Spacer(Modifier.width(8.dp))
                                    }
                                    Text(
                                        text = when (val t = ui.target) {
                                            is ChatTarget.Fairy -> "Fairy"
                                            is ChatTarget.Short -> t.title.ifBlank { "New conversation" }
                                        },
                                        maxLines = 1,
                                        overflow = TextOverflow.Ellipsis,
                                        style = MaterialTheme.typography.titleMedium.copy(color = palette.ink)
                                    )
                                }

                                IconButton(
                                    onClick = { viewModel.setInChatSearchOpen(!ui.inChatSearchOpen) }
                                ) {
                                    Icon(
                                        imageVector = Icons.Rounded.Search,
                                        contentDescription = "Search in conversation",
                                        tint = palette.ink
                                    )
                                }
                            }
                        }

                        AnimatedVisibility(
                            visible = ui.inChatSearchOpen,
                            enter = expandVertically() + fadeIn(),
                            exit = shrinkVertically() + fadeOut()
                        ) {
                            InChatSearchBar(
                                query = ui.inChatSearchQuery,
                                currentIndex = safeCursor,
                                matchCount = searchMatchPositions.size,
                                onQueryChange = viewModel::updateInChatSearchQuery,
                                onPrevOlder = {
                                    if (searchMatchPositions.isNotEmpty()) {
                                        searchCursor = (safeCursor + 1) % searchMatchPositions.size
                                    }
                                },
                                onNextNewer = {
                                    if (searchMatchPositions.isNotEmpty()) {
                                        searchCursor = (safeCursor - 1 + searchMatchPositions.size) % searchMatchPositions.size
                                    }
                                },
                                onClose = { viewModel.setInChatSearchOpen(false) }
                            )
                        }
                    }

                    // Compact + Attachment Popover anchored directly beside the + button
                    Box(
                        modifier = Modifier
                            .align(Alignment.BottomStart)
                            .padding(start = 18.dp, bottom = 6.dp)
                    ) {
                        androidx.compose.animation.AnimatedVisibility(
                            visible = attachMenuOpen,
                            enter = fadeIn(tween(150)) + expandVertically(expandFrom = Alignment.Bottom),
                            exit = fadeOut(tween(110)) + shrinkVertically(shrinkTowards = Alignment.Bottom)
                        ) {
                            AttachmentPopover(
                                onCamera = {
                                    attachMenuOpen = false
                                    val granted = ContextCompat.checkSelfPermission(
                                        context,
                                        Manifest.permission.CAMERA
                                    ) == PackageManager.PERMISSION_GRANTED
                                    if (granted) launchCameraNow() else cameraPermLauncher.launch(Manifest.permission.CAMERA)
                                },
                                onPhotos = {
                                    attachMenuOpen = false
                                    photoPicker.launch(
                                        PickVisualMediaRequest(ActivityResultContracts.PickVisualMedia.ImageOnly)
                                    )
                                },
                                onFiles = {
                                    attachMenuOpen = false
                                    filePicker.launch(arrayOf("*/*"))
                                }
                            )
                        }
                    }

                    // Desktop-style floating Model & Thinking Effort popover anchored above composer
                    Box(
                        modifier = Modifier
                            .align(Alignment.BottomCenter)
                            .fillMaxWidth()
                            .padding(horizontal = 14.dp, vertical = 6.dp)
                    ) {
                        androidx.compose.animation.AnimatedVisibility(
                            visible = modelMenuOpen,
                            enter = fadeIn(tween(150)) + expandVertically(expandFrom = Alignment.Bottom),
                            exit = fadeOut(tween(110)) + shrinkVertically(shrinkTowards = Alignment.Bottom)
                        ) {
                            ModelPickerPopover(
                                state = ui.activeModelState,
                                saving = ui.isSavingModel,
                                onSelectModel = { slug ->
                                    viewModel.selectModel(slug, null)
                                },
                                onSelectEffort = { effort ->
                                    val m = ui.activeModelState.model
                                    if (m.isNotBlank()) viewModel.selectModel(m, effort)
                                }
                            )
                        }
                    }
                }

                ComposerBar(
                    ui = ui,
                    voiceAmplitude = voiceAmp,
                    onInputChange = viewModel::updateInput,
                    onSend = {
                        modelMenuOpen = false
                        attachMenuOpen = false
                        haptic.performHapticFeedback(HapticFeedbackType.TextHandleMove)
                        viewModel.sendCurrentInput()
                    },
                    onStop = {
                        haptic.performHapticFeedback(HapticFeedbackType.TextHandleMove)
                        viewModel.stopStreaming()
                    },
                    onToggleAttachMenu = {
                        modelMenuOpen = false
                        attachMenuOpen = !attachMenuOpen
                    },
                    onToggleModelMenu = {
                        attachMenuOpen = false
                        val opening = !modelMenuOpen
                        modelMenuOpen = opening
                        if (opening) {
                            viewModel.refreshModelCatalog(short = ui.target is ChatTarget.Short)
                        }
                    },
                    onRemoveImage = viewModel::removeAttachedImage,
                    onRemoveFile = viewModel::removeAttachedFile,
                    onClearReply = { viewModel.setReplyingTo(null) },
                    onStartVoice = {
                        modelMenuOpen = false
                        attachMenuOpen = false
                        val granted = ContextCompat.checkSelfPermission(
                            context,
                            Manifest.permission.RECORD_AUDIO
                        ) == PackageManager.PERMISSION_GRANTED
                        if (granted) {
                            haptic.performHapticFeedback(HapticFeedbackType.LongPress)
                            viewModel.startVoiceRecording()
                        } else {
                            micPermLauncher.launch(Manifest.permission.RECORD_AUDIO)
                        }
                    },
                    onFinishVoice = {
                        haptic.performHapticFeedback(HapticFeedbackType.TextHandleMove)
                        viewModel.finishVoiceRecording()
                    },
                    onCancelVoice = viewModel::cancelVoiceRecording
                )
            }
        }
    }

    // iMessage-style Blurred Full-Screen Focus Overlay (Focused Bubble + Reply / Copy / Select text, NO emojis)
    androidx.compose.animation.AnimatedVisibility(
        visible = messageActionTarget != null,
        enter = fadeIn(tween(180)),
        exit = fadeOut(tween(140)),
        modifier = Modifier.fillMaxSize()
    ) {
        messageActionTarget?.let { (fairyMsg, isUser, rawText) ->
            Box(
                modifier = Modifier
                    .fillMaxSize()
                    .background(Color.Black.copy(alpha = 0.38f))
                    .clickable(
                        interactionSource = remember { MutableInteractionSource() },
                        indication = null
                    ) { messageActionTarget = null }
                    .padding(horizontal = 20.dp),
                contentAlignment = Alignment.Center
            ) {
                Column(
                    modifier = Modifier.fillMaxWidth(),
                    horizontalAlignment = if (isUser) Alignment.End else Alignment.Start,
                    verticalArrangement = Arrangement.spacedBy(12.dp)
                ) {
                    // Focused Bubble Preview (capped at 320.dp + scrollable so Reply/Copy/Select text is ALWAYS visible!)
                    val bubbleShape = if (isUser) {
                        RoundedCornerShape(topStart = 20.dp, topEnd = 20.dp, bottomStart = 20.dp, bottomEnd = 6.dp)
                    } else {
                        RoundedCornerShape(topStart = 20.dp, topEnd = 20.dp, bottomStart = 6.dp, bottomEnd = 20.dp)
                    }
                    Box(
                        modifier = Modifier
                            .widthIn(max = 324.dp)
                            .heightIn(max = 320.dp)
                            .shadow(16.dp, bubbleShape)
                            .clip(bubbleShape)
                            .background(if (isUser) palette.userBubble else palette.fairyBubble)
                            .then(
                                if (!isUser || palette.isDark) {
                                    Modifier.border(
                                        palette.cardBorderWidth,
                                        if (isUser) palette.border else palette.fairyBubbleBorder,
                                        bubbleShape
                                    )
                                } else Modifier
                            )
                            .verticalScroll(rememberScrollState())
                            .clickable(
                                interactionSource = remember { MutableInteractionSource() },
                                indication = null
                            ) {}
                            .padding(horizontal = 16.dp, vertical = 12.dp)
                    ) {
                        if (isUser) {
                            Text(
                                text = rawText,
                                style = MaterialTheme.typography.bodyLarge.copy(color = palette.userBubbleInk)
                            )
                        } else {
                            MarkdownText(markdown = rawText)
                        }
                    }

                    // Compact Floating Action Card (Reply / Copy / Select text)
                    val cardShape = RoundedCornerShape(18.dp)
                    Column(
                        modifier = Modifier
                            .width(196.dp)
                            .shadow(18.dp, cardShape)
                            .clip(cardShape)
                            .background(palette.canvas)
                            .border(palette.cardBorderWidth, palette.border, cardShape)
                            .padding(6.dp),
                        verticalArrangement = Arrangement.spacedBy(2.dp)
                    ) {
                        if (fairyMsg != null) {
                            FocusMenuItem(
                                icon = Icons.Outlined.Reply,
                                label = "Reply",
                                onClick = {
                                    viewModel.setReplyingTo(fairyMsg)
                                    messageActionTarget = null
                                }
                            )
                        }
                        FocusMenuItem(
                            icon = Icons.Outlined.ContentCopy,
                            label = "Copy",
                            onClick = {
                                clipboard.setText(AnnotatedString(rawText))
                                viewModel.showToast("Copied")
                                messageActionTarget = null
                            }
                        )
                        FocusMenuItem(
                            icon = Icons.Outlined.SelectAll,
                            label = "Select text",
                            onClick = {
                                selectTextModal = rawText
                                messageActionTarget = null
                            }
                        )
                    }
                }
            }
        }
    }

    // Free Text Selection Modal (opened only when user picks "Select text")
    selectTextModal?.let { textToSelect ->
        AlertDialog(
            onDismissRequest = { selectTextModal = null },
            containerColor = palette.canvas,
            titleContentColor = palette.ink,
            textContentColor = palette.ink,
            title = { Text("Select text", style = MaterialTheme.typography.titleMedium) },
            text = {
                Box(
                    modifier = Modifier
                        .heightIn(max = 420.dp)
                        .verticalScroll(rememberScrollState())
                ) {
                    SelectionContainer {
                        Text(
                            text = textToSelect,
                            style = MaterialTheme.typography.bodyLarge.copy(color = palette.ink)
                        )
                    }
                }
            },
            confirmButton = {
                TextButton(onClick = { selectTextModal = null }) {
                    Text("Done", color = palette.accent, fontWeight = FontWeight.Medium)
                }
            }
        )
    }

    } // end root Box

    // Long-press Delete dialog for short conversations
    deleteCandidate?.let { item ->
        AlertDialog(
            onDismissRequest = { deleteCandidate = null },
            containerColor = palette.canvas,
            titleContentColor = palette.ink,
            textContentColor = palette.inkSecondary,
            title = { Text("Delete conversation?", style = MaterialTheme.typography.titleMedium) },
            text = { Text(item.title, maxLines = 2, overflow = TextOverflow.Ellipsis) },
            confirmButton = {
                TextButton(
                    onClick = {
                        viewModel.deleteShort(item.id)
                        deleteCandidate = null
                    }
                ) {
                    Text("Delete", color = palette.error, fontWeight = FontWeight.Medium)
                }
            },
            dismissButton = {
                TextButton(onClick = { deleteCandidate = null }) {
                    Text("Cancel", color = palette.inkSecondary)
                }
            }
        )
    }

    if (ui.showSettings) {
        SettingsSheet(
            settings = ui.settings,
            onDismiss = { viewModel.setShowSettings(false) },
            onSaveConnection = viewModel::updateSettings,
            onInstantChange = viewModel::updatePreferencesInstant,
            onTestConnection = viewModel::testConnection
        )
    }
}

@Composable
private fun InChatSearchBar(
    query: String,
    currentIndex: Int,
    matchCount: Int,
    onQueryChange: (String) -> Unit,
    onPrevOlder: () -> Unit,
    onNextNewer: () -> Unit,
    onClose: () -> Unit
) {
    val palette = LocalFairyPalette.current
    Row(
        modifier = Modifier
            .fillMaxWidth()
            .padding(horizontal = 14.dp)
            .clip(RoundedCornerShape(14.dp))
            .background(palette.sidebar)
            .border(palette.cardBorderWidth, palette.border, RoundedCornerShape(14.dp))
            .padding(horizontal = 12.dp, vertical = 6.dp),
        verticalAlignment = Alignment.CenterVertically
    ) {
        Icon(
            imageVector = Icons.Rounded.Search,
            contentDescription = null,
            tint = palette.inkTertiary,
            modifier = Modifier.size(18.dp)
        )
        Spacer(Modifier.width(8.dp))
        Box(modifier = Modifier.weight(1f)) {
            if (query.isEmpty()) {
                Text(
                    text = "Search in this conversation...",
                    style = MaterialTheme.typography.bodyMedium.copy(color = palette.inkTertiary)
                )
            }
            BasicTextField(
                value = query,
                onValueChange = onQueryChange,
                singleLine = true,
                textStyle = MaterialTheme.typography.bodyMedium.copy(color = palette.ink),
                cursorBrush = SolidColor(palette.accent),
                modifier = Modifier.fillMaxWidth()
            )
        }
        if (query.isNotBlank()) {
            Text(
                text = if (matchCount > 0) "${currentIndex + 1}/$matchCount" else "0/0",
                style = MaterialTheme.typography.labelSmall.copy(color = palette.inkSecondary),
                modifier = Modifier.padding(horizontal = 6.dp)
            )
            IconButton(
                onClick = onPrevOlder,
                enabled = matchCount > 0,
                modifier = Modifier.size(28.dp)
            ) {
                Icon(
                    imageVector = Icons.Rounded.KeyboardArrowUp,
                    contentDescription = "Older match",
                    tint = if (matchCount > 0) palette.ink else palette.inkTertiary,
                    modifier = Modifier.size(18.dp)
                )
            }
            IconButton(
                onClick = onNextNewer,
                enabled = matchCount > 0,
                modifier = Modifier.size(28.dp)
            ) {
                Icon(
                    imageVector = Icons.Rounded.KeyboardArrowDown,
                    contentDescription = "Newer match",
                    tint = if (matchCount > 0) palette.ink else palette.inkTertiary,
                    modifier = Modifier.size(18.dp)
                )
            }
        }
        IconButton(onClick = onClose, modifier = Modifier.size(28.dp)) {
            Icon(
                imageVector = Icons.Rounded.Close,
                contentDescription = "Close search",
                tint = palette.inkSecondary,
                modifier = Modifier.size(16.dp)
            )
        }
    }
}

@OptIn(ExperimentalFoundationApi::class)
@Composable
private fun FairyDrawerContent(
    ui: ChatUiState,
    onSelectFairy: () -> Unit,
    onSelectShort: (ShortSummary) -> Unit,
    onCreateShort: () -> Unit,
    onSearchQueryChange: (String) -> Unit,
    onLongPressShort: (ShortSummary) -> Unit,
    onOpenSettings: () -> Unit
) {
    val palette = LocalFairyPalette.current
    var searchOpen by remember { mutableStateOf(false) }

    val filteredShorts = remember(ui.shorts, ui.drawerSearchQuery, ui.settings.showFairyTasks) {
        val base = if (ui.settings.showFairyTasks) ui.shorts else ui.shorts.filterNot { it.byFairy }
        val q = ui.drawerSearchQuery.trim()
        if (q.isEmpty()) base else base.filter { it.title.contains(q, ignoreCase = true) }
    }

    ModalDrawerSheet(
        drawerContainerColor = palette.sidebar,
        drawerContentColor = palette.ink,
        modifier = Modifier.width(296.dp)
    ) {
        Column(
            modifier = Modifier
                .fillMaxHeight()
                .statusBarsPadding()
                .navigationBarsPadding()
                .padding(horizontal = 12.dp, vertical = 14.dp)
        ) {
            // Row 1: Talk with Fairy (custom thin-stroke Big Eye icon)
            val fairySelected = ui.target is ChatTarget.Fairy
            val fairyBg by animateColorAsState(
                if (fairySelected) palette.activePill else Color.Transparent,
                label = "navFairyBg"
            )
            val fairyInk = if (fairySelected) palette.activePillInk else palette.ink
            Row(
                modifier = Modifier
                    .fillMaxWidth()
                    .height(44.dp)
                    .clip(RoundedCornerShape(12.dp))
                    .background(fairyBg)
                    .clickable(onClick = onSelectFairy)
                    .padding(horizontal = 12.dp),
                verticalAlignment = Alignment.CenterVertically
            ) {
                FairyLineEyeIcon(color = fairyInk, size = 20.dp)
                Spacer(Modifier.width(12.dp))
                Text(
                    text = "Talk with Fairy",
                    style = MaterialTheme.typography.bodyLarge.copy(
                        color = fairyInk,
                        fontWeight = if (fairySelected) FontWeight.Medium else FontWeight.Normal
                    )
                )
            }

            // Row 2: New conversation
            Row(
                modifier = Modifier
                    .fillMaxWidth()
                    .height(44.dp)
                    .clip(RoundedCornerShape(12.dp))
                    .clickable(onClick = onCreateShort)
                    .padding(horizontal = 12.dp),
                verticalAlignment = Alignment.CenterVertically
            ) {
                Icon(
                    imageVector = Icons.Rounded.Add,
                    contentDescription = null,
                    tint = palette.ink,
                    modifier = Modifier.size(20.dp)
                )
                Spacer(Modifier.width(12.dp))
                Text(
                    text = "New conversation",
                    style = MaterialTheme.typography.bodyLarge.copy(color = palette.ink)
                )
            }

            // Row 3: Search (short conversations)
            val searchBg by animateColorAsState(
                if (searchOpen) palette.surface else Color.Transparent,
                label = "navSearchBg"
            )
            Row(
                modifier = Modifier
                    .fillMaxWidth()
                    .height(44.dp)
                    .clip(RoundedCornerShape(12.dp))
                    .background(searchBg)
                    .clickable {
                        searchOpen = !searchOpen
                        if (!searchOpen) onSearchQueryChange("")
                    }
                    .padding(horizontal = 12.dp),
                verticalAlignment = Alignment.CenterVertically
            ) {
                Icon(
                    imageVector = Icons.Rounded.Search,
                    contentDescription = null,
                    tint = palette.ink,
                    modifier = Modifier.size(20.dp)
                )
                Spacer(Modifier.width(12.dp))
                Text(
                    text = "Search",
                    style = MaterialTheme.typography.bodyLarge.copy(color = palette.ink)
                )
            }

            AnimatedVisibility(
                visible = searchOpen,
                enter = expandVertically() + fadeIn(),
                exit = shrinkVertically() + fadeOut()
            ) {
                Row(
                    modifier = Modifier
                        .fillMaxWidth()
                        .padding(top = 6.dp, start = 4.dp, end = 4.dp)
                        .height(38.dp)
                        .clip(RoundedCornerShape(10.dp))
                        .background(palette.canvas)
                        .border(1.dp, palette.border, RoundedCornerShape(10.dp))
                        .padding(horizontal = 10.dp),
                    verticalAlignment = Alignment.CenterVertically
                ) {
                    Box(modifier = Modifier.weight(1f)) {
                        if (ui.drawerSearchQuery.isEmpty()) {
                            Text(
                                text = "Search conversations...",
                                style = MaterialTheme.typography.bodyMedium.copy(color = palette.inkTertiary)
                            )
                        }
                        BasicTextField(
                            value = ui.drawerSearchQuery,
                            onValueChange = onSearchQueryChange,
                            singleLine = true,
                            textStyle = MaterialTheme.typography.bodyMedium.copy(color = palette.ink),
                            cursorBrush = SolidColor(palette.accent),
                            modifier = Modifier.fillMaxWidth()
                        )
                    }
                    if (ui.drawerSearchQuery.isNotEmpty()) {
                        IconButton(
                            onClick = { onSearchQueryChange("") },
                            modifier = Modifier.size(24.dp)
                        ) {
                            Icon(
                                imageVector = Icons.Rounded.Close,
                                contentDescription = "Clear",
                                tint = palette.inkTertiary,
                                modifier = Modifier.size(14.dp)
                            )
                        }
                    }
                }
            }

            Spacer(Modifier.height(10.dp))
            Box(Modifier.fillMaxWidth().padding(horizontal = 8.dp).height(1.dp).background(palette.divider))
            Spacer(Modifier.height(8.dp))

            // Clean short conversation titles (NO chat icon, NO trash icon, NO gray subtitle — long-press to Delete)
            LazyColumn(
                modifier = Modifier.weight(1f).fillMaxWidth(),
                verticalArrangement = Arrangement.spacedBy(2.dp)
            ) {
                items(filteredShorts, key = { it.id }) { item ->
                    val selected = ui.target is ChatTarget.Short && ui.target.id == item.id
                    val bg by animateColorAsState(
                        if (selected) palette.activePill else Color.Transparent,
                        label = "shortRowBg"
                    )
                    val textColor = if (selected) palette.activePillInk else palette.ink
                    Box(
                        modifier = Modifier
                            .fillMaxWidth()
                            .height(40.dp)
                            .clip(RoundedCornerShape(10.dp))
                            .background(bg)
                            .combinedClickable(
                                onClick = { onSelectShort(item) },
                                onLongClick = { onLongPressShort(item) }
                            )
                            .padding(horizontal = 12.dp),
                        contentAlignment = Alignment.CenterStart
                    ) {
                        Text(
                            text = item.title,
                            maxLines = 1,
                            overflow = TextOverflow.Ellipsis,
                            style = MaterialTheme.typography.bodyMedium.copy(
                                color = textColor,
                                fontWeight = if (selected) FontWeight.Medium else FontWeight.Normal
                            )
                        )
                    }
                }
            }

            Spacer(Modifier.height(8.dp))
            Box(Modifier.fillMaxWidth().padding(horizontal = 8.dp).height(1.dp).background(palette.divider))
            Spacer(Modifier.height(6.dp))

            // Bottom: Settings only
            Row(
                modifier = Modifier
                    .fillMaxWidth()
                    .height(44.dp)
                    .clip(RoundedCornerShape(12.dp))
                    .clickable(onClick = onOpenSettings)
                    .padding(horizontal = 12.dp),
                verticalAlignment = Alignment.CenterVertically
            ) {
                Icon(
                    imageVector = Icons.Outlined.Settings,
                    contentDescription = null,
                    tint = palette.ink,
                    modifier = Modifier.size(19.dp)
                )
                Spacer(Modifier.width(12.dp))
                Text(
                    text = "Settings",
                    style = MaterialTheme.typography.bodyLarge.copy(color = palette.ink)
                )
            }
        }
    }
}

@Composable
private fun FairyMessageList(
    messages: List<FairyMessage>,
    hasMore: Boolean,
    isLoadingOlder: Boolean,
    stream: StreamingState,
    deliveries: List<MobileDelivery>,
    onSaveDelivery: (MobileDelivery) -> Unit,
    onOpenDelivery: (MobileDelivery) -> Unit,
    onShareDelivery: (MobileDelivery) -> Unit,
    searchQuery: String,
    focusedSearchIndex: Int?,
    scrollToBottomTick: Int,
    onLoadOlder: () -> Unit,
    onLongPressMessage: (FairyMessage) -> Unit
) {
    val palette = LocalFairyPalette.current
    val listState = rememberLazyListState()
    val reversedMessages = remember(messages) { messages.asReversed() }
    val animatedMessageIds = remember { mutableStateMapOf<String, Boolean>() }
    val streamOffset = deliveries.size

    // Immediately snap to index 0 (bottom) when user sends a message so Compose's reverseLayout
    // key-anchoring NEVER hides the newly inserted user bubble or streaming reply off-screen!
    LaunchedEffect(scrollToBottomTick) {
        if (scrollToBottomTick > 0) {
            listState.scrollToItem(0)
        }
    }

    // Keep pinned to bottom while streaming if user hasn't scrolled far up
    LaunchedEffect(messages.size, stream.active, stream.text.length) {
        if (searchQuery.isBlank() && listState.firstVisibleItemIndex <= 2 && (messages.isNotEmpty() || stream.active)) {
            listState.scrollToItem(0)
        }
    }

    // Scroll smoothly to the focused search match whenever user jumps ↑ / ↓
    LaunchedEffect(focusedSearchIndex, searchQuery) {
        if (focusedSearchIndex != null && searchQuery.isNotBlank()) {
            val targetIdx = (focusedSearchIndex + streamOffset).coerceIn(0, (reversedMessages.size + streamOffset - 1).coerceAtLeast(0))
            listState.animateScrollToItem(targetIdx)
        }
    }

    // Trigger on-demand pagination when scrolling near the top (oldest end of reverseLayout list)
    val shouldLoadMore by remember(reversedMessages.size, hasMore, isLoadingOlder) {
        derivedStateOf {
            if (!hasMore || isLoadingOlder || reversedMessages.isEmpty()) return@derivedStateOf false
            val lastVisible = listState.layoutInfo.visibleItemsInfo.lastOrNull()?.index ?: 0
            lastVisible >= reversedMessages.size - 4
        }
    }
    LaunchedEffect(shouldLoadMore) {
        if (shouldLoadMore) onLoadOlder()
    }

    if (messages.isEmpty() && !stream.active && deliveries.isEmpty()) {
        EyeEmptyState(
            title = timeGreeting(),
            subtitle = "Connected to Fairy. What are we working on?"
        )
        return
    }

    // reverseLayout = true -> opens IMMEDIATELY at the very bottom with zero scroll jump!
    LazyColumn(
        state = listState,
        reverseLayout = true,
        modifier = Modifier.fillMaxSize(),
        contentPadding = PaddingValues(start = 16.dp, end = 16.dp, top = 112.dp, bottom = 14.dp),
        verticalArrangement = Arrangement.spacedBy(12.dp)
    ) {
        if (deliveries.isNotEmpty()) {
            items(deliveries.sortedByDescending { it.createdMs }, key = { "delivery_${it.id}" }) { d ->
                DeliveryCard(delivery = d, onOpen = { onOpenDelivery(d) }, onShare = { onShareDelivery(d) }, onSave = { onSaveDelivery(d) })
            }
        }

        items(reversedMessages, key = { it.id }) { msg ->
            val dimmed = searchQuery.isNotBlank() && !msg.text.contains(searchQuery.trim(), ignoreCase = true)
            val animate = remember(msg.id) {
                msg.animateOnAppear && animatedMessageIds[msg.id] != true
            }
            SmsBubbleEntrance(
                messageId = msg.id,
                animate = animate,
                onStart = { animatedMessageIds[msg.id] = true }
            ) {
                if (msg.role == "user") {
                    UserBubbleRow(
                        text = msg.text,
                        voice = msg.voice,
                        reaction = msg.reaction,
                        replyPreview = msg.replyTo?.text,
                        searchQuery = searchQuery,
                        dimmed = dimmed,
                        onLongPress = { onLongPressMessage(msg) }
                    )
                } else {
                    FairyBubbleRow(
                        text = msg.text,
                        replyPreview = msg.replyTo?.text,
                        searchQuery = searchQuery,
                        dimmed = dimmed,
                        onLongPress = { onLongPressMessage(msg) }
                    )
                }
            }
        }

        if (isLoadingOlder) {
            item(key = "loading_older") {
                Box(
                    modifier = Modifier.fillMaxWidth().padding(vertical = 8.dp),
                    contentAlignment = Alignment.Center
                ) {
                    CircularProgressIndicator(
                        modifier = Modifier.size(18.dp),
                        strokeWidth = 2.dp,
                        color = palette.inkTertiary
                    )
                }
            }
        }
    }
}

@Composable
private fun ShortMessageList(
    turns: List<ShortTurn>,
    pendingQuestion: String?,
    stream: StreamingState,
    liveTask: ActiveShortTask?,
    deliveries: List<MobileDelivery>,
    onSaveDelivery: (MobileDelivery) -> Unit,
    onOpenDelivery: (MobileDelivery) -> Unit,
    onShareDelivery: (MobileDelivery) -> Unit,
    title: String,
    searchQuery: String,
    focusedSearchIndex: Int?,
    scrollToBottomTick: Int,
    onLongPressText: (Boolean, String) -> Unit
) {
    val listState = rememberLazyListState()
    val liveItems = if (liveTask != null) 1 else 0
    val streamItems = if (liveTask == null && (stream.active || stream.text.isNotEmpty())) 1 else 0
    val pendingItems = if (liveTask == null && pendingQuestion != null) 1 else 0
    val headerOffset = liveItems + streamItems + pendingItems + deliveries.size

    // Immediately snap to index 0 (bottom) when user sends a question so reverseLayout key-anchoring
    // NEVER pushes the newly inserted user bubble + streaming reply off the bottom of the screen!
    LaunchedEffect(scrollToBottomTick) {
        if (scrollToBottomTick > 0) {
            listState.scrollToItem(0)
        }
    }

    LaunchedEffect(liveTask?.id) {
        if (liveTask != null) listState.scrollToItem(0)
    }

    LaunchedEffect(turns.size, pendingQuestion, stream.active, stream.text.length) {
        if (liveTask == null && searchQuery.isBlank() && listState.firstVisibleItemIndex <= 2 && (turns.isNotEmpty() || pendingQuestion != null || stream.active)) {
            listState.scrollToItem(0)
        }
    }

    LaunchedEffect(focusedSearchIndex, searchQuery) {
        if (focusedSearchIndex != null && searchQuery.isNotBlank()) {
            val maxIdx = (turns.size * 2 + headerOffset - 1).coerceAtLeast(0)
            listState.animateScrollToItem((focusedSearchIndex + headerOffset).coerceIn(0, maxIdx))
        }
    }

    if (turns.isEmpty() && pendingQuestion == null && !stream.active && liveTask == null && deliveries.isEmpty()) {
        EyeEmptyState(
            title = if (title == "New conversation") "New conversation" else title,
            subtitle = "Independent short conversation."
        )
        return
    }

    val flatItems = remember(turns) {
        buildList<Triple<String, Boolean, String>> {
            turns.forEachIndexed { idx, t ->
                add(Triple("q-$idx", true, t.question))
                t.messages.forEachIndexed { mi, message ->
                    if (message.text.isNotBlank()) {
                        add(Triple("m-$idx-$mi", message.role == "user", message.text))
                    }
                }
                if (t.answer.isNotBlank()) add(Triple("a-$idx", false, t.answer))
            }
        }.asReversed()
    }

    LazyColumn(
        state = listState,
        reverseLayout = true,
        modifier = Modifier.fillMaxSize(),
        contentPadding = PaddingValues(start = 18.dp, end = 18.dp, top = 112.dp, bottom = 14.dp),
        verticalArrangement = Arrangement.spacedBy(18.dp)
    ) {
        val live = liveTask
        if (live != null) {
            item(key = "short_live_task_${live.id}") {
                LiveTaskTimeline(
                    task = live,
                    searchQuery = searchQuery,
                    onLongPressText = onLongPressText
                )
            }
        } else {
            if (stream.active || stream.text.isNotEmpty()) {
                item(key = "short_live_stream") {
                    StreamingMessageRow(stream = stream, useBubble = false)
                }
            }

            if (pendingQuestion != null) {
                item(key = "short_pending_q") {
                    UserBubbleRow(
                        text = pendingQuestion,
                        voice = false,
                        reaction = null,
                        replyPreview = null,
                        searchQuery = searchQuery,
                        dimmed = false,
                        onLongPress = { onLongPressText(true, pendingQuestion) }
                    )
                }
            }
        }

        if (deliveries.isNotEmpty()) {
            items(deliveries.sortedByDescending { it.createdMs }, key = { "short_delivery_${it.id}" }) { d ->
                DeliveryCard(delivery = d, onOpen = { onOpenDelivery(d) }, onShare = { onShareDelivery(d) }, onSave = { onSaveDelivery(d) })
            }
        }

        items(flatItems, key = { it.first }) { (_, isUser, text) ->
            val dimmed = searchQuery.isNotBlank() && !text.contains(searchQuery.trim(), ignoreCase = true)
            if (isUser) {
                UserBubbleRow(
                    text = text,
                    voice = false,
                    reaction = null,
                    replyPreview = null,
                    searchQuery = searchQuery,
                    dimmed = dimmed,
                    onLongPress = { onLongPressText(true, text) }
                )
            } else {
                ShortAssistantRow(
                    text = text,
                    searchQuery = searchQuery,
                    dimmed = dimmed,
                    onLongPress = { onLongPressText(false, text) }
                )
            }
        }
    }
}

@Composable
private fun LiveTaskTimeline(
    task: ActiveShortTask,
    searchQuery: String,
    onLongPressText: (Boolean, String) -> Unit
) {
    val palette = LocalFairyPalette.current
    var summaryOpen by remember(task.id) { mutableStateOf(false) }
    val expandedGroups = remember(task.id) { mutableStateMapOf<String, Boolean>() }
    val expandedSteps = remember(task.id) { mutableStateMapOf<String, Boolean>() }
    val timelineMessages = task.messages.filterNot { it.id.startsWith("queued-steer-") }
    val segments = remember(timelineMessages, task.steps) {
        val out = mutableListOf<Pair<TaskMessage, List<TaskStep>>>()
        var cursor = 0
        timelineMessages.forEach { message ->
            val end = message.stepCount.coerceIn(cursor, task.steps.size)
            out += message to task.steps.subList(cursor, end)
            cursor = end
        }
        out.toList() to task.steps.subList(cursor, task.steps.size).toList()
    }
    val messageSegments = segments.first
    val currentSteps = segments.second
    val summaryText = task.summary?.trim().orEmpty()
    val terminalLabel = when (task.state) {
        "stopped" -> "已停止"
        "failed" -> "已失败"
        else -> null
    }
    val canExpand = currentSteps.isNotEmpty() && (summaryText.isNotEmpty() || terminalLabel != null)

    Column(
        modifier = Modifier.fillMaxWidth(),
        verticalArrangement = Arrangement.spacedBy(8.dp)
    ) {
        if (task.question.isNotBlank()) {
            UserBubbleRow(
                text = task.question,
                voice = false,
                reaction = null,
                replyPreview = null,
                searchQuery = searchQuery,
                dimmed = false,
                onLongPress = { onLongPressText(true, task.question) }
            )
        }

        messageSegments.forEach { (message, priorSteps) ->
            if (priorSteps.isNotEmpty()) GroupedTaskSteps(priorSteps, expandedGroups)
            if (message.role == "user") {
                UserBubbleRow(
                    text = message.text,
                    voice = false,
                    reaction = null,
                    replyPreview = null,
                    searchQuery = searchQuery,
                    dimmed = false,
                    onLongPress = { onLongPressText(true, message.text) }
                )
            } else {
                Text(
                    text = message.text,
                    style = MaterialTheme.typography.bodyMedium.copy(
                        color = palette.ink,
                        lineHeight = 21.sp
                    ),
                    modifier = Modifier
                        .fillMaxWidth()
                        .padding(vertical = 4.dp)
                )
            }
        }

        TaskSummaryRow(
            summary = summaryText.takeIf { it.isNotEmpty() },
            terminalLabel = terminalLabel,
            canExpand = canExpand,
            expanded = summaryOpen,
            onToggle = { summaryOpen = !summaryOpen }
        )
        if (summaryOpen && currentSteps.isNotEmpty()) {
            TaskStepList(currentSteps, expandedSteps)
        }
    }
}

@Composable
private fun TaskSummaryRow(
    summary: String?,
    terminalLabel: String?,
    canExpand: Boolean,
    expanded: Boolean,
    onToggle: () -> Unit
) {
    val palette = LocalFairyPalette.current
    val label = summary?.trim().takeUnless { it.isNullOrEmpty() } ?: terminalLabel ?: "Thinking..."
    Row(
        modifier = Modifier
            .fillMaxWidth()
            .then(if (canExpand) Modifier.clickable(onClick = onToggle) else Modifier)
            .padding(vertical = 4.dp),
        verticalAlignment = Alignment.CenterVertically,
        horizontalArrangement = Arrangement.spacedBy(8.dp)
    ) {
        if (terminalLabel == null) {
            ThinkingBlobsIndicator(size = 22.dp, color = palette.thinkingBlobs)
        }
        Row(
            modifier = Modifier.weight(1f, fill = false),
            verticalAlignment = Alignment.CenterVertically,
            horizontalArrangement = Arrangement.spacedBy(4.dp)
        ) {
            Text(
                text = label,
                style = MaterialTheme.typography.bodyMedium.copy(color = palette.ink, lineHeight = 21.sp),
                modifier = Modifier.weight(1f, fill = false)
            )
            if (canExpand) {
                Box(
                    modifier = Modifier.size(28.dp),
                    contentAlignment = Alignment.Center
                ) {
                    Icon(
                        imageVector = Icons.Rounded.KeyboardArrowDown,
                        contentDescription = if (expanded) "Collapse" else "Expand",
                        tint = palette.inkSecondary,
                        modifier = Modifier
                            .size(18.dp)
                            .rotate(if (expanded) 0f else -90f)
                    )
                }
            }
        }
    }
}
private enum class TaskGroupCategory { COMMAND, READ, EDIT, TOOL }

private fun taskGroupCategory(step: TaskStep): TaskGroupCategory {
    return when (step.stepType) {
        "file" -> if (step.text.startsWith("Read", ignoreCase = true) || step.text.startsWith("View", ignoreCase = true)) {
            TaskGroupCategory.READ
        } else {
            TaskGroupCategory.EDIT
        }
        "command" -> TaskGroupCategory.COMMAND
        "read" -> TaskGroupCategory.READ
        "edit" -> TaskGroupCategory.EDIT
        else -> TaskGroupCategory.TOOL
    }
}

@Composable
private fun GroupedTaskSteps(
    steps: List<TaskStep>,
    expandedGroups: MutableMap<String, Boolean>
) {
    val visible = remember(steps) { steps.filter { it.stepType != "think" } }
    if (visible.isEmpty()) return
    val groups = remember(visible) {
        val out = mutableListOf<Pair<TaskGroupCategory, MutableList<TaskStep>>>()
        for (step in visible) {
            val category = taskGroupCategory(step)
            val last = out.lastOrNull()
            if (last != null && last.first == category) last.second.add(step)
            else out.add(category to mutableListOf(step))
        }
        out.map { it.first to it.second.toList() }
    }
    Column(
        modifier = Modifier.fillMaxWidth(),
        verticalArrangement = Arrangement.spacedBy(2.dp)
    ) {
        groups.forEach { (category, group) ->
            val key = "${category.name}:${group.firstOrNull()?.id.orEmpty()}"
            GroupedTaskStepRow(
                category = category,
                steps = group,
                expanded = expandedGroups[key] == true,
                onToggle = { expandedGroups[key] = expandedGroups[key] != true }
            )
        }
    }
}

@Composable
private fun GroupedTaskStepRow(
    category: TaskGroupCategory,
    steps: List<TaskStep>,
    expanded: Boolean,
    onToggle: () -> Unit
) {
    val palette = LocalFairyPalette.current
    val count = if (category == TaskGroupCategory.READ || category == TaskGroupCategory.EDIT) {
        steps.sumOf { step ->
            val lines = step.detail?.lines()?.count { it.isNotBlank() } ?: 0
            maxOf(1, lines)
        }
    } else {
        steps.size
    }
    val (verb, noun) = when (category) {
        TaskGroupCategory.COMMAND -> "Ran" to "command"
        TaskGroupCategory.READ -> "Read" to "file"
        TaskGroupCategory.EDIT -> "Edited" to "file"
        TaskGroupCategory.TOOL -> "Used" to "tool"
    }
    val label = "$verb " + if (count == 1) "a $noun" else "$count ${noun}s"
    val failed = steps.any { it.ok == false }
    val detailText = steps.joinToString("\n\n") { step ->
        step.detail?.takeIf { it.isNotBlank() } ?: step.text
    }
    Column(modifier = Modifier.fillMaxWidth()) {
        Row(
            modifier = Modifier
                .fillMaxWidth()
                .clickable(onClick = onToggle)
                .padding(vertical = 4.dp),
            verticalAlignment = Alignment.CenterVertically,
            horizontalArrangement = Arrangement.spacedBy(5.dp)
        ) {
            Text(
                text = label,
                style = MaterialTheme.typography.bodyMedium.copy(color = palette.inkSecondary, lineHeight = 21.sp),
                modifier = Modifier.weight(1f, fill = false)
            )
            Box(
                modifier = Modifier
                    .size(28.dp)
                    .clickable(onClick = onToggle),
                contentAlignment = Alignment.Center
            ) {
                Icon(
                    imageVector = Icons.Rounded.KeyboardArrowDown,
                    contentDescription = if (expanded) "Collapse" else "Expand",
                    tint = palette.inkSecondary,
                    modifier = Modifier.size(16.dp).rotate(if (expanded) 0f else -90f)
                )
            }
            if (failed) {
                Text(
                    text = "Failed",
                    style = MaterialTheme.typography.labelSmall.copy(color = palette.error)
                )
            }
        }
        if (expanded) {
            TaskDetailBox(detailText)
        }
    }
}

@Composable
private fun TaskStepList(
    steps: List<TaskStep>,
    expandedSteps: MutableMap<String, Boolean>
) {
    val visible = remember(steps) { steps.filter { it.stepType != "think" } }
    if (visible.isEmpty()) return
    Column(
        modifier = Modifier
            .fillMaxWidth()
            .padding(start = 24.dp),
        verticalArrangement = Arrangement.spacedBy(2.dp)
    ) {
        visible.forEach { step ->
            TaskStepRow(
                step = step,
                expanded = expandedSteps[step.id] == true,
                onToggle = { expandedSteps[step.id] = expandedSteps[step.id] != true }
            )
        }
    }
}

@Composable
private fun TaskStepRow(
    step: TaskStep,
    expanded: Boolean,
    onToggle: () -> Unit
) {
    val palette = LocalFairyPalette.current
    val detail = step.detail?.trim()?.takeIf { it.isNotEmpty() }
    val label = step.text.ifBlank { "Using tool" }
    Column(modifier = Modifier.fillMaxWidth()) {
        Row(
            modifier = Modifier
                .fillMaxWidth()
                .then(if (detail != null) Modifier.clickable(onClick = onToggle) else Modifier)
                .padding(vertical = 4.dp),
            verticalAlignment = Alignment.CenterVertically,
            horizontalArrangement = Arrangement.spacedBy(5.dp)
        ) {
            Text(
                text = label,
                style = MaterialTheme.typography.bodyMedium.copy(color = palette.inkSecondary, lineHeight = 21.sp),
                modifier = Modifier.weight(1f, fill = false)
            )
            if (detail != null) {
                Box(
                    modifier = Modifier.size(28.dp),
                    contentAlignment = Alignment.Center
                ) {
                    Icon(
                        imageVector = Icons.Rounded.KeyboardArrowDown,
                        contentDescription = if (expanded) "Collapse" else "Expand",
                        tint = palette.inkSecondary,
                        modifier = Modifier.size(15.dp).rotate(if (expanded) 0f else -90f)
                    )
                }
            }
            if (step.ok == false) {
                Text(
                    text = "Failed",
                    style = MaterialTheme.typography.labelSmall.copy(color = palette.error)
                )
            }
            val duration = step.durMs
            if (duration != null && duration >= 300 && step.ok != null) {
                Text(
                    text = formatStepDuration(duration),
                    style = MaterialTheme.typography.labelSmall.copy(color = palette.inkTertiary)
                )
            }
        }
        if (expanded && detail != null) {
            TaskDetailBox(detail)
        }
    }
}

@Composable
private fun TaskDetailBox(text: String) {
    val palette = LocalFairyPalette.current
    Text(
        text = text,
        style = MaterialTheme.typography.bodySmall.copy(
            color = palette.ink,
            fontFamily = FontFamily.Monospace,
            lineHeight = 18.sp
        ),
        modifier = Modifier
            .fillMaxWidth()
            .padding(start = 14.dp, top = 2.dp, bottom = 6.dp)
            .clip(RoundedCornerShape(6.dp))
            .background(palette.codeBg)
            .border(1.dp, palette.codeBorder, RoundedCornerShape(6.dp))
            .padding(horizontal = 10.dp, vertical = 8.dp)
    )
}

private fun formatStepDuration(ms: Long): String =
    if (ms < 10_000) "${(ms / 100) / 10.0}s" else "${ms / 1000}s"
@OptIn(ExperimentalFoundationApi::class)
@Composable
private fun DeliveryCard(
    delivery: MobileDelivery,
    onOpen: () -> Unit,
    onShare: () -> Unit,
    onSave: () -> Unit
) {
    val palette = LocalFairyPalette.current
    val context = LocalContext.current
    val preview by produceState<Bitmap?>(initialValue = null, delivery.id, delivery.localPath, delivery.savedLocation) {
        value = withContext(Dispatchers.IO) { DeliveryStore.decodePreview(context, delivery) }
    }
    val shape = RoundedCornerShape(16.dp)
    Row(
        modifier = Modifier.fillMaxWidth(),
        horizontalArrangement = Arrangement.Start
    ) {
        Column(
            modifier = Modifier
                .widthIn(max = 320.dp)
                .clip(shape)
                .background(palette.fairyBubble)
                .border(palette.cardBorderWidth, palette.fairyBubbleBorder, shape)
                .combinedClickable(onClick = onOpen, onLongClick = onShare)
                .padding(horizontal = 12.dp, vertical = 10.dp),
            verticalArrangement = Arrangement.spacedBy(8.dp)
        ) {
            if (delivery.kind == "image" && preview != null) {
                Image(
                    bitmap = preview!!.asImageBitmap(),
                    contentDescription = delivery.name,
                    contentScale = ContentScale.Crop,
                    modifier = Modifier
                        .fillMaxWidth()
                        .heightIn(max = 220.dp)
                        .clip(RoundedCornerShape(10.dp))
                )
                Text(
                    text = delivery.name,
                    style = MaterialTheme.typography.labelSmall.copy(color = palette.inkSecondary),
                    maxLines = 1,
                    overflow = TextOverflow.Ellipsis
                )
            } else {
                Row(
                    verticalAlignment = Alignment.CenterVertically,
                    horizontalArrangement = Arrangement.spacedBy(8.dp)
                ) {
                    Icon(
                        imageVector = Icons.Outlined.Description,
                        contentDescription = null,
                        tint = palette.inkSecondary,
                        modifier = Modifier.size(22.dp)
                    )
                    Column(modifier = Modifier.weight(1f)) {
                        Text(
                            text = delivery.name,
                            style = MaterialTheme.typography.bodyMedium.copy(color = palette.ink),
                            maxLines = 2,
                            overflow = TextOverflow.Ellipsis
                        )
                        Text(
                            text = DeliveryStore.formatSize(delivery.size),
                            style = MaterialTheme.typography.labelSmall.copy(color = palette.inkTertiary)
                        )
                    }
                }
            }
            if (!delivery.caption.isNullOrBlank()) {
                Text(
                    text = delivery.caption,
                    style = MaterialTheme.typography.bodyMedium.copy(color = palette.inkSecondary)
                )
            }
            Row(
                modifier = Modifier.fillMaxWidth(),
                horizontalArrangement = Arrangement.End
            ) {
                Row(
                    modifier = Modifier
                        .clip(RoundedCornerShape(999.dp))
                        .background(if (delivery.saved) palette.surface else palette.sendBtnBg)
                        .clickable(enabled = !delivery.saved, onClick = onSave)
                        .padding(horizontal = 12.dp, vertical = 6.dp),
                    verticalAlignment = Alignment.CenterVertically,
                    horizontalArrangement = Arrangement.spacedBy(4.dp)
                ) {
                    if (delivery.saved) {
                        Icon(
                            imageVector = Icons.Rounded.Check,
                            contentDescription = null,
                            tint = palette.success,
                            modifier = Modifier.size(14.dp)
                        )
                    }
                    Text(
                        text = if (delivery.saved) "已保存" else "保存",
                        style = MaterialTheme.typography.labelMedium.copy(
                            color = if (delivery.saved) palette.success else palette.sendBtnFg
                        )
                    )
                }
            }
        }
    }
}

@Composable
private fun EyeEmptyState(title: String, subtitle: String) {
    val palette = LocalFairyPalette.current
    Column(
        modifier = Modifier
            .fillMaxSize()
            .padding(horizontal = 32.dp),
        verticalArrangement = Arrangement.Center,
        horizontalAlignment = Alignment.CenterHorizontally
    ) {
        FairyEye(size = 76.dp, thinking = false, still = false)
        Spacer(Modifier.height(18.dp))
        Text(
            text = title,
            style = MaterialTheme.typography.displaySmall.copy(color = palette.ink),
            textAlign = TextAlign.Center
        )
        Spacer(Modifier.height(8.dp))
        Text(
            text = subtitle,
            style = MaterialTheme.typography.bodyMedium.copy(color = palette.inkSecondary),
            textAlign = TextAlign.Center
        )
    }
}

@Composable
private fun SmsBubbleEntrance(
    messageId: String,
    animate: Boolean,
    onStart: () -> Unit,
    content: @Composable () -> Unit
) {
    val alpha = remember(messageId) { Animatable(if (animate) 0f else 1f) }
    val offsetY = remember(messageId) { Animatable(if (animate) 22f else 0f) }
    val scale = remember(messageId) { Animatable(if (animate) 0.96f else 1f) }
    LaunchedEffect(messageId) {
        if (animate) {
            onStart()
            coroutineScope {
                launch { alpha.animateTo(1f, tween(220, easing = FastOutSlowInEasing)) }
                launch { offsetY.animateTo(0f, spring(dampingRatio = 0.88f, stiffness = 380f)) }
                launch { scale.animateTo(1f, spring(dampingRatio = 0.88f, stiffness = 380f)) }
            }
        }
    }
    Box(
        modifier = Modifier
            .fillMaxWidth()
            .graphicsLayer {
                this.alpha = alpha.value
                this.translationY = offsetY.value.dp.toPx()
                this.scaleX = scale.value
                this.scaleY = scale.value
            }
    ) {
        content()
    }
}

@OptIn(ExperimentalFoundationApi::class)
@Composable
private fun UserBubbleRow(
    text: String,
    voice: Boolean,
    reaction: String?,
    replyPreview: String?,
    searchQuery: String,
    dimmed: Boolean,
    onLongPress: () -> Unit
) {
    val palette = LocalFairyPalette.current
    val shape = RoundedCornerShape(topStart = 20.dp, topEnd = 20.dp, bottomStart = 20.dp, bottomEnd = 6.dp)
    Row(
        modifier = Modifier
            .fillMaxWidth()
            .alpha(if (dimmed) 0.35f else 1f),
        horizontalArrangement = Arrangement.End
    ) {
        Box {
            Column(
                modifier = Modifier
                    .widthIn(max = 304.dp)
                    .clip(shape)
                    .background(palette.userBubble)
                    .then(
                        if (palette.isDark) {
                            Modifier.border(palette.cardBorderWidth, palette.border, shape)
                        } else Modifier
                    )
                    .combinedClickable(onClick = {}, onLongClick = onLongPress)
                    .padding(horizontal = 15.dp, vertical = 10.dp)
            ) {
                if (!replyPreview.isNullOrBlank()) {
                    Text(
                        text = replyPreview,
                        maxLines = 1,
                        overflow = TextOverflow.Ellipsis,
                        style = MaterialTheme.typography.labelSmall.copy(color = palette.userBubbleInk.copy(alpha = 0.85f)),
                        modifier = Modifier
                            .padding(bottom = 5.dp)
                            .clip(RoundedCornerShape(8.dp))
                            .background(Color.White.copy(alpha = 0.16f))
                            .padding(horizontal = 8.dp, vertical = 4.dp)
                    )
                }
                if (voice) {
                    Row(
                        verticalAlignment = Alignment.CenterVertically,
                        modifier = Modifier.padding(bottom = 2.dp)
                    ) {
                        Icon(
                            imageVector = Icons.Rounded.GraphicEq,
                            contentDescription = null,
                            tint = palette.userBubbleInk.copy(alpha = 0.85f),
                            modifier = Modifier.size(13.dp)
                        )
                        Spacer(Modifier.width(4.dp))
                        Text(
                            text = "Voice",
                            style = MaterialTheme.typography.labelSmall.copy(color = palette.userBubbleInk.copy(alpha = 0.85f))
                        )
                    }
                }
                Text(
                    text = highlightSearchText(text, searchQuery),
                    style = MaterialTheme.typography.bodyLarge.copy(color = palette.userBubbleInk)
                )
            }
            if (!reaction.isNullOrBlank()) {
                Box(
                    modifier = Modifier
                        .align(Alignment.TopStart)
                        .offset(x = (-12).dp, y = (-12).dp)
                        .clip(CircleShape)
                        .background(palette.composer)
                        .border(1.dp, palette.border, CircleShape)
                        .padding(horizontal = 6.dp, vertical = 2.dp)
                ) {
                    Text(text = reaction, fontSize = 12.sp)
                }
            }
        }
    }
}

/** Fairy reply bubble — clean bubble with NO avatar next to it */
@OptIn(ExperimentalFoundationApi::class)
@Composable
private fun FairyBubbleRow(
    text: String,
    replyPreview: String?,
    searchQuery: String,
    dimmed: Boolean,
    onLongPress: () -> Unit
) {
    val palette = LocalFairyPalette.current
    val shape = RoundedCornerShape(topStart = 20.dp, topEnd = 20.dp, bottomStart = 6.dp, bottomEnd = 20.dp)
    Row(
        modifier = Modifier
            .fillMaxWidth()
            .alpha(if (dimmed) 0.35f else 1f),
        horizontalArrangement = Arrangement.Start
    ) {
        Column(
            modifier = Modifier
                .widthIn(max = 318.dp)
                .clip(shape)
                .background(palette.fairyBubble)
                .border(palette.cardBorderWidth, palette.fairyBubbleBorder, shape)
                .combinedClickable(onClick = {}, onLongClick = onLongPress)
                .padding(horizontal = 15.dp, vertical = 11.dp)
        ) {
            if (!replyPreview.isNullOrBlank()) {
                Text(
                    text = replyPreview,
                    maxLines = 1,
                    overflow = TextOverflow.Ellipsis,
                    style = MaterialTheme.typography.labelSmall.copy(color = palette.inkSecondary),
                    modifier = Modifier
                        .padding(bottom = 5.dp)
                        .clip(RoundedCornerShape(8.dp))
                        .background(palette.surface)
                        .padding(horizontal = 8.dp, vertical = 4.dp)
                )
            }
            MarkdownText(markdown = text, highlightQuery = searchQuery)
        }
    }
}

/** Plain editorial AI reply for short conversations (no bubble) */
@OptIn(ExperimentalFoundationApi::class)
@Composable
private fun ShortAssistantRow(
    text: String,
    searchQuery: String,
    dimmed: Boolean,
    onLongPress: () -> Unit
) {
    Box(
        modifier = Modifier
            .fillMaxWidth()
            .alpha(if (dimmed) 0.35f else 1f)
            .combinedClickable(onClick = {}, onLongClick = onLongPress)
            .padding(horizontal = 2.dp)
    ) {
        MarkdownText(markdown = text, highlightQuery = searchQuery)
    }
}

@Composable
private fun ShimmerThinkingLabel(text: String, modifier: Modifier = Modifier) {
    val palette = LocalFairyPalette.current
    val transition = rememberInfiniteTransition(label = "shimmer")
    val x by transition.animateFloat(
        initialValue = -160f,
        targetValue = 420f,
        animationSpec = infiniteRepeatable(
            animation = tween(durationMillis = 1500, easing = LinearEasing),
            repeatMode = RepeatMode.Restart
        ),
        label = "shimmerX"
    )
    val brush = Brush.linearGradient(
        colors = listOf(
            palette.inkSecondary.copy(alpha = 0.55f),
            palette.ink,
            palette.inkSecondary.copy(alpha = 0.55f)
        ),
        start = androidx.compose.ui.geometry.Offset(x - 90f, 0f),
        end = androidx.compose.ui.geometry.Offset(x + 90f, 0f)
    )
    Text(
        text = text,
        style = MaterialTheme.typography.bodyMedium.copy(brush = brush, lineHeight = 21.sp),
        modifier = modifier
    )
}

@Composable
private fun StreamingMessageRow(stream: StreamingState, useBubble: Boolean) {
    val palette = LocalFairyPalette.current
    var showReasoning by remember { mutableStateOf(false) }
    val shape = RoundedCornerShape(topStart = 20.dp, topEnd = 20.dp, bottomStart = 6.dp, bottomEnd = 20.dp)

    val contentModifier = if (useBubble) {
        Modifier
            .widthIn(max = 318.dp)
            .clip(shape)
            .background(palette.fairyBubble)
            .border(palette.cardBorderWidth, palette.fairyBubbleBorder, shape)
            .animateContentSize(spring(dampingRatio = 0.85f, stiffness = 420f))
            .padding(horizontal = 15.dp, vertical = 11.dp)
    } else {
        Modifier
            .fillMaxWidth()
            .animateContentSize(spring(dampingRatio = 0.85f, stiffness = 420f))
            .padding(horizontal = 2.dp)
    }

    Row(
        modifier = Modifier.fillMaxWidth(),
        horizontalArrangement = Arrangement.Start
    ) {
        Column(
            modifier = contentModifier,
            verticalArrangement = Arrangement.spacedBy(8.dp)
        ) {
            if (!useBubble && (stream.text.isEmpty() || stream.statusHint != null)) {
                Row(
                    verticalAlignment = Alignment.CenterVertically,
                    horizontalArrangement = Arrangement.spacedBy(8.dp)
                ) {
                    ThinkingBlobsIndicator(size = 22.dp, color = palette.thinkingBlobs)
                    ShimmerThinkingLabel(text = stream.statusHint ?: "Thinking...")
                }
            }

            if (stream.reasoning.isNotBlank()) {
                Column(
                    modifier = Modifier
                        .fillMaxWidth()
                        .clip(RoundedCornerShape(10.dp))
                        .background(palette.surface)
                        .clickable { showReasoning = !showReasoning }
                        .padding(horizontal = 10.dp, vertical = 6.dp)
                ) {
                    Row(
                        modifier = Modifier.fillMaxWidth(),
                        horizontalArrangement = Arrangement.SpaceBetween,
                        verticalAlignment = Alignment.CenterVertically
                    ) {
                        Text(
                            text = "Reasoning",
                            style = MaterialTheme.typography.labelSmall.copy(color = palette.inkSecondary)
                        )
                        Icon(
                            imageVector = if (showReasoning) Icons.Rounded.ExpandLess else Icons.Rounded.ExpandMore,
                            contentDescription = null,
                            tint = palette.inkSecondary,
                            modifier = Modifier.size(15.dp)
                        )
                    }
                    AnimatedVisibility(
                        visible = showReasoning,
                        enter = expandVertically() + fadeIn(),
                        exit = shrinkVertically() + fadeOut()
                    ) {
                        Text(
                            text = stream.reasoning,
                            style = MaterialTheme.typography.bodyMedium.copy(
                                color = palette.inkSecondary,
                                fontSize = 12.5.sp,
                                lineHeight = 18.sp
                            ),
                            modifier = Modifier.padding(top = 4.dp)
                        )
                    }
                }
            }

            if (stream.text.isNotEmpty()) {
                MarkdownText(markdown = stream.text)
            }
        }
    }
}

@Composable
private fun ModelPickerPopover(
    state: ModelState,
    saving: Boolean,
    onSelectModel: (String) -> Unit,
    onSelectEffort: (String) -> Unit
) {
    val palette = LocalFairyPalette.current
    val shape = RoundedCornerShape(20.dp)
    Column(
        modifier = Modifier
            .fillMaxWidth()
            .clip(shape)
            .background(palette.canvas)
            .border(palette.cardBorderWidth, palette.border, shape)
            .padding(10.dp),
        verticalArrangement = Arrangement.spacedBy(8.dp)
    ) {
        if (state.models.isEmpty()) {
            Text(
                text = state.displayName,
                style = MaterialTheme.typography.bodyMedium.copy(color = palette.inkSecondary),
                modifier = Modifier.padding(horizontal = 10.dp, vertical = 6.dp)
            )
        } else {
            Column(verticalArrangement = Arrangement.spacedBy(2.dp)) {
                state.models.forEach { m ->
                    val active = m.slug == state.model
                    Row(
                        modifier = Modifier
                            .fillMaxWidth()
                            .height(38.dp)
                            .clip(RoundedCornerShape(10.dp))
                            .background(if (active) palette.activePill else Color.Transparent)
                            .clickable(enabled = !saving) { onSelectModel(m.slug) }
                            .padding(horizontal = 12.dp),
                        verticalAlignment = Alignment.CenterVertically,
                        horizontalArrangement = Arrangement.SpaceBetween
                    ) {
                        Text(
                            text = m.displayName,
                            maxLines = 1,
                            overflow = TextOverflow.Ellipsis,
                            style = MaterialTheme.typography.bodyMedium.copy(
                                color = if (active) palette.activePillInk else palette.ink,
                                fontWeight = if (active) FontWeight.Medium else FontWeight.Normal
                            ),
                            modifier = Modifier.weight(1f)
                        )
                        if (active) {
                            Icon(
                                imageVector = Icons.Rounded.Check,
                                contentDescription = null,
                                tint = palette.activePillInk,
                                modifier = Modifier.size(16.dp)
                            )
                        }
                    }
                }
            }
        }

        if (state.efforts.isNotEmpty()) {
            Box(Modifier.fillMaxWidth().padding(horizontal = 4.dp).height(1.dp).background(palette.divider))
            Column(
                modifier = Modifier.padding(horizontal = 4.dp, vertical = 2.dp),
                verticalArrangement = Arrangement.spacedBy(6.dp)
            ) {
                Row(
                    modifier = Modifier.fillMaxWidth(),
                    horizontalArrangement = Arrangement.SpaceBetween
                ) {
                    Text(
                        text = "Thinking effort",
                        style = MaterialTheme.typography.labelSmall.copy(color = palette.inkSecondary)
                    )
                    Text(
                        text = effortLabel(state.effort),
                        style = MaterialTheme.typography.labelSmall.copy(
                            color = palette.ink,
                            fontWeight = FontWeight.Medium
                        )
                    )
                }
                Row(
                    modifier = Modifier
                        .fillMaxWidth()
                        .clip(RoundedCornerShape(12.dp))
                        .background(palette.surface)
                        .padding(3.dp),
                    horizontalArrangement = Arrangement.spacedBy(3.dp)
                ) {
                    state.efforts.forEach { ef ->
                        val active = ef == state.effort
                        Box(
                            modifier = Modifier
                                .weight(1f)
                                .height(30.dp)
                                .clip(RoundedCornerShape(9.dp))
                                .background(if (active) palette.activePill else Color.Transparent)
                                .clickable(enabled = !saving) { onSelectEffort(ef) },
                            contentAlignment = Alignment.Center
                        ) {
                            Text(
                                text = effortLabel(ef),
                                maxLines = 1,
                                style = MaterialTheme.typography.labelSmall.copy(
                                    color = if (active) palette.activePillInk else palette.inkSecondary,
                                    fontWeight = if (active) FontWeight.Medium else FontWeight.Normal
                                )
                            )
                        }
                    }
                }
            }
        }
    }
}

@Composable
private fun FocusMenuItem(
    icon: androidx.compose.ui.graphics.vector.ImageVector,
    label: String,
    onClick: () -> Unit
) {
    val palette = LocalFairyPalette.current
    Row(
        modifier = Modifier
            .fillMaxWidth()
            .height(44.dp)
            .clip(RoundedCornerShape(12.dp))
            .clickable(onClick = onClick)
            .padding(horizontal = 12.dp),
        verticalAlignment = Alignment.CenterVertically,
        horizontalArrangement = Arrangement.spacedBy(12.dp)
    ) {
        Icon(
            imageVector = icon,
            contentDescription = null,
            tint = palette.ink,
            modifier = Modifier.size(19.dp)
        )
        Text(
            text = label,
            style = MaterialTheme.typography.bodyLarge.copy(color = palette.ink)
        )
    }
}

@Composable
private fun AttachmentPopover(
    onCamera: () -> Unit,
    onPhotos: () -> Unit,
    onFiles: () -> Unit
) {
    val palette = LocalFairyPalette.current
    val shape = RoundedCornerShape(16.dp)
    Column(
        modifier = Modifier
            .width(164.dp)
            .clip(shape)
            .background(palette.canvas)
            .border(palette.cardBorderWidth, palette.border, shape)
            .padding(5.dp),
        verticalArrangement = Arrangement.spacedBy(2.dp)
    ) {
        AttachmentMenuItem(icon = Icons.Outlined.PhotoCamera, label = "Camera", onClick = onCamera)
        AttachmentMenuItem(icon = Icons.Outlined.Image, label = "Photos", onClick = onPhotos)
        AttachmentMenuItem(icon = Icons.Outlined.Description, label = "Files", onClick = onFiles)
    }
}

@Composable
private fun AttachmentMenuItem(
    icon: androidx.compose.ui.graphics.vector.ImageVector,
    label: String,
    onClick: () -> Unit
) {
    val palette = LocalFairyPalette.current
    Row(
        modifier = Modifier
            .fillMaxWidth()
            .height(38.dp)
            .clip(RoundedCornerShape(10.dp))
            .clickable(onClick = onClick)
            .padding(horizontal = 10.dp),
        verticalAlignment = Alignment.CenterVertically,
        horizontalArrangement = Arrangement.spacedBy(10.dp)
    ) {
        Icon(
            imageVector = icon,
            contentDescription = null,
            tint = palette.ink,
            modifier = Modifier.size(18.dp)
        )
        Text(
            text = label,
            style = MaterialTheme.typography.bodyMedium.copy(color = palette.ink)
        )
    }
}

@Composable
private fun ComposerBar(
    ui: ChatUiState,
    voiceAmplitude: Float,
    onInputChange: (String) -> Unit,
    onSend: () -> Unit,
    onStop: () -> Unit,
    onToggleAttachMenu: () -> Unit,
    onToggleModelMenu: () -> Unit,
    onRemoveImage: (String) -> Unit,
    onRemoveFile: (String) -> Unit,
    onClearReply: () -> Unit,
    onStartVoice: () -> Unit,
    onFinishVoice: () -> Unit,
    onCancelVoice: () -> Unit
) {
    val palette = LocalFairyPalette.current
    val activeShortTask = ui.liveTask?.takeIf { it.isActive && (ui.target as? ChatTarget.Short)?.id == it.convId }
    val queuedMessages = ui.liveTask?.takeIf { (ui.target as? ChatTarget.Short)?.id == it.convId }?.queued.orEmpty()
    val canSteer = activeShortTask != null && ui.inputText.isNotBlank()
    val isStreaming = ui.activeStream.active
    // Main chat keeps the send arrow; only short conversations/tasks show stop.
    val showStop = ui.target is ChatTarget.Short && isStreaming && !canSteer
    val canSend = ui.inputText.isNotBlank() || ui.attachedImages.isNotEmpty() || ui.attachedFiles.isNotEmpty()
    val modelState = ui.activeModelState

    Box(
        modifier = Modifier
            .fillMaxWidth()
            .background(palette.canvas)
            .navigationBarsPadding()
            .padding(horizontal = 14.dp, vertical = 10.dp)
    ) {
        Column(
            modifier = Modifier
                .fillMaxWidth()
                .clip(RoundedCornerShape(24.dp))
                .background(palette.composer)
                .border(
                    width = palette.cardBorderWidth,
                    color = if (ui.isRecording) palette.accent else palette.border,
                    shape = RoundedCornerShape(24.dp)
                )
                .animateContentSize(spring(dampingRatio = 0.82f, stiffness = 460f))
                .padding(horizontal = 14.dp, vertical = 10.dp)
        ) {
            if (queuedMessages.isNotEmpty()) {
                Column(
                    modifier = Modifier
                        .fillMaxWidth()
                        .padding(bottom = 8.dp),
                    verticalArrangement = Arrangement.spacedBy(4.dp)
                ) {
                    queuedMessages.forEach { message ->
                        Row(
                            modifier = Modifier
                                .fillMaxWidth()
                                .clip(RoundedCornerShape(10.dp))
                                .background(palette.surface)
                                .padding(horizontal = 10.dp, vertical = 6.dp),
                            verticalAlignment = Alignment.CenterVertically,
                            horizontalArrangement = Arrangement.spacedBy(6.dp)
                        ) {
                            Text(
                                text = message,
                                style = MaterialTheme.typography.bodyMedium.copy(color = palette.inkSecondary),
                                maxLines = 2,
                                overflow = TextOverflow.Ellipsis,
                                modifier = Modifier.weight(1f)
                            )
                        }
                    }
                }
            }
            // Quoted Reply preview bar
            AnimatedVisibility(
                visible = ui.replyingTo != null,
                enter = expandVertically() + fadeIn(),
                exit = shrinkVertically() + fadeOut()
            ) {
                ui.replyingTo?.let { rep ->
                    Row(
                        modifier = Modifier
                            .fillMaxWidth()
                            .padding(bottom = 8.dp)
                            .clip(RoundedCornerShape(10.dp))
                            .background(palette.surface)
                            .padding(horizontal = 10.dp, vertical = 6.dp),
                        verticalAlignment = Alignment.CenterVertically,
                        horizontalArrangement = Arrangement.SpaceBetween
                    ) {
                        Row(
                            verticalAlignment = Alignment.CenterVertically,
                            horizontalArrangement = Arrangement.spacedBy(6.dp),
                            modifier = Modifier.weight(1f)
                        ) {
                            Icon(
                                imageVector = Icons.Outlined.Reply,
                                contentDescription = null,
                                tint = palette.inkSecondary,
                                modifier = Modifier.size(14.dp)
                            )
                            Text(
                                text = rep.text,
                                maxLines = 1,
                                overflow = TextOverflow.Ellipsis,
                                style = MaterialTheme.typography.labelSmall.copy(color = palette.inkSecondary)
                            )
                        }
                        Icon(
                            imageVector = Icons.Rounded.Close,
                            contentDescription = "Cancel reply",
                            tint = palette.inkTertiary,
                            modifier = Modifier
                                .size(15.dp)
                                .clickable(onClick = onClearReply)
                        )
                    }
                }
            }

            // Attached images + file chips strip
            AnimatedVisibility(
                visible = ui.attachedImages.isNotEmpty() || ui.attachedFiles.isNotEmpty() || ui.isUploadingFile,
                enter = expandVertically() + fadeIn(),
                exit = shrinkVertically() + fadeOut()
            ) {
                LazyRow(
                    horizontalArrangement = Arrangement.spacedBy(8.dp),
                    verticalAlignment = Alignment.CenterVertically,
                    modifier = Modifier.padding(bottom = 10.dp)
                ) {
                    items(ui.attachedImages, key = { it.id }) { img ->
                        Box(modifier = Modifier.size(62.dp)) {
                            Image(
                                bitmap = img.preview.asImageBitmap(),
                                contentDescription = null,
                                contentScale = ContentScale.Crop,
                                modifier = Modifier
                                    .fillMaxSize()
                                    .clip(RoundedCornerShape(12.dp))
                                    .border(1.dp, palette.border, RoundedCornerShape(12.dp))
                            )
                            Box(
                                modifier = Modifier
                                    .align(Alignment.TopEnd)
                                    .padding(3.dp)
                                    .size(20.dp)
                                    .clip(CircleShape)
                                    .background(Color.Black.copy(alpha = 0.65f))
                                    .clickable { onRemoveImage(img.id) },
                                contentAlignment = Alignment.Center
                            ) {
                                Icon(
                                    imageVector = Icons.Rounded.Close,
                                    contentDescription = "Remove image",
                                    tint = Color.White,
                                    modifier = Modifier.size(12.dp)
                                )
                            }
                        }
                    }

                    items(ui.attachedFiles, key = { it.id }) { file ->
                        Row(
                            modifier = Modifier
                                .clip(RoundedCornerShape(12.dp))
                                .background(palette.surface)
                                .border(1.dp, palette.border, RoundedCornerShape(12.dp))
                                .padding(horizontal = 10.dp, vertical = 7.dp),
                            verticalAlignment = Alignment.CenterVertically,
                            horizontalArrangement = Arrangement.spacedBy(6.dp)
                        ) {
                            Icon(
                                imageVector = Icons.Outlined.Description,
                                contentDescription = null,
                                tint = palette.inkSecondary,
                                modifier = Modifier.size(15.dp)
                            )
                            Text(
                                text = file.name,
                                maxLines = 1,
                                overflow = TextOverflow.Ellipsis,
                                style = MaterialTheme.typography.labelMedium.copy(color = palette.ink),
                                modifier = Modifier.widthIn(max = 140.dp)
                            )
                            Icon(
                                imageVector = Icons.Rounded.Close,
                                contentDescription = "Remove file",
                                tint = palette.inkTertiary,
                                modifier = Modifier
                                    .size(15.dp)
                                    .clickable { onRemoveFile(file.id) }
                            )
                        }
                    }

                    if (ui.isUploadingFile) {
                        item(key = "uploading_file") {
                            Row(
                                modifier = Modifier
                                    .clip(RoundedCornerShape(12.dp))
                                    .background(palette.surface)
                                    .padding(horizontal = 10.dp, vertical = 7.dp),
                                verticalAlignment = Alignment.CenterVertically,
                                horizontalArrangement = Arrangement.spacedBy(6.dp)
                            ) {
                                CircularProgressIndicator(
                                    modifier = Modifier.size(13.dp),
                                    strokeWidth = 1.8.dp,
                                    color = palette.accent
                                )
                                Text(
                                    text = "Uploading...",
                                    style = MaterialTheme.typography.labelSmall.copy(color = palette.inkSecondary)
                                )
                            }
                        }
                    }
                }
            }

            AnimatedContent(
                targetState = when {
                    ui.isRecording -> "recording"
                    ui.isTranscribing -> "transcribing"
                    else -> "text"
                },
                transitionSpec = { fadeIn(tween(180)) togetherWith fadeOut(tween(120)) },
                label = "composerMode"
            ) { mode ->
                when (mode) {
                    "recording" -> {
                        Row(
                            modifier = Modifier
                                .fillMaxWidth()
                                .padding(vertical = 4.dp),
                            verticalAlignment = Alignment.CenterVertically,
                            horizontalArrangement = Arrangement.SpaceBetween
                        ) {
                            IconButton(
                                onClick = onCancelVoice,
                                modifier = Modifier
                                    .size(36.dp)
                                    .clip(CircleShape)
                                    .background(palette.surface)
                            ) {
                                Icon(
                                    imageVector = Icons.Rounded.Close,
                                    contentDescription = "Cancel recording",
                                    tint = palette.inkSecondary,
                                    modifier = Modifier.size(18.dp)
                                )
                            }

                            LiveWaveformBar(
                                amplitude = voiceAmplitude,
                                modifier = Modifier
                                    .weight(1f)
                                    .height(34.dp)
                                    .padding(horizontal = 14.dp)
                            )

                            Box(
                                modifier = Modifier
                                    .size(38.dp)
                                    .clip(CircleShape)
                                    .background(palette.sendBtnBg)
                                    .clickable(onClick = onFinishVoice),
                                contentAlignment = Alignment.Center
                            ) {
                                Icon(
                                    imageVector = Icons.Rounded.ArrowUpward,
                                    contentDescription = "Send voice",
                                    tint = palette.sendBtnFg,
                                    modifier = Modifier.size(19.dp)
                                )
                            }
                        }
                    }

                    "transcribing" -> {
                        Row(
                            modifier = Modifier
                                .fillMaxWidth()
                                .padding(vertical = 10.dp),
                            verticalAlignment = Alignment.CenterVertically,
                            horizontalArrangement = Arrangement.Center
                        ) {
                            CircularProgressIndicator(
                                modifier = Modifier.size(16.dp),
                                strokeWidth = 2.dp,
                                color = palette.accent
                            )
                            Spacer(Modifier.width(10.dp))
                            Text(
                                text = "Transcribing...",
                                style = MaterialTheme.typography.bodyMedium.copy(color = palette.inkSecondary)
                            )
                        }
                    }

                    else -> {
                        Column(verticalArrangement = Arrangement.spacedBy(8.dp)) {
                            Box(
                                modifier = Modifier
                                    .fillMaxWidth()
                                    .padding(horizontal = 4.dp, vertical = 4.dp)
                            ) {
                                if (ui.inputText.isEmpty()) {
                                    Text(
                                        text = when (ui.target) {
                                            is ChatTarget.Fairy -> "Message Fairy..."
                                            is ChatTarget.Short -> "Ask anything..."
                                        },
                                        style = MaterialTheme.typography.bodyLarge.copy(color = palette.inkTertiary)
                                    )
                                }
                                BasicTextField(
                                    value = ui.inputText,
                                    onValueChange = onInputChange,
                                    textStyle = MaterialTheme.typography.bodyLarge.copy(color = palette.ink),
                                    cursorBrush = SolidColor(palette.accent),
                                    maxLines = 6,
                                    modifier = Modifier.fillMaxWidth()
                                )
                            }

                            Row(
                                modifier = Modifier.fillMaxWidth(),
                                verticalAlignment = Alignment.CenterVertically,
                                horizontalArrangement = Arrangement.SpaceBetween
                            ) {
                                // Left: + button + Borderless Model · Effort trigger
                                Row(
                                    verticalAlignment = Alignment.CenterVertically,
                                    horizontalArrangement = Arrangement.spacedBy(2.dp),
                                    modifier = Modifier.widthIn(max = 230.dp)
                                ) {
                                    IconButton(
                                        onClick = onToggleAttachMenu,
                                        modifier = Modifier.size(32.dp)
                                    ) {
                                        Icon(
                                            imageVector = Icons.Rounded.Add,
                                            contentDescription = "Attach",
                                            tint = palette.inkSecondary,
                                            modifier = Modifier.size(20.dp)
                                        )
                                    }
                                    Row(
                                        modifier = Modifier
                                            .clip(RoundedCornerShape(8.dp))
                                            .clickable(onClick = onToggleModelMenu)
                                            .padding(horizontal = 4.dp, vertical = 5.dp),
                                        verticalAlignment = Alignment.CenterVertically
                                    ) {
                                        Text(
                                            text = modelState.displayName,
                                            maxLines = 1,
                                            overflow = TextOverflow.Ellipsis,
                                            style = MaterialTheme.typography.labelMedium.copy(
                                                color = palette.ink,
                                                fontWeight = FontWeight.Medium
                                            ),
                                            modifier = Modifier.weight(1f, fill = false)
                                        )
                                        val ef = effortLabel(modelState.effort)
                                        if (ef.isNotEmpty()) {
                                            Text(
                                                text = " · $ef",
                                                maxLines = 1,
                                                style = MaterialTheme.typography.labelMedium.copy(
                                                    color = palette.inkSecondary,
                                                    fontWeight = FontWeight.Normal
                                                )
                                            )
                                        }
                                    }
                                }

                                // Right: Voice + Send (photo icon moved into + menu)
                                Row(
                                    verticalAlignment = Alignment.CenterVertically,
                                    horizontalArrangement = Arrangement.spacedBy(4.dp)
                                ) {
                                    if (!showStop) {
                                        IconButton(
                                            onClick = onStartVoice,
                                            modifier = Modifier.size(34.dp)
                                        ) {
                                            Icon(
                                                imageVector = Icons.Rounded.Mic,
                                                contentDescription = "Voice input",
                                                tint = palette.inkSecondary,
                                                modifier = Modifier.size(19.dp)
                                            )
                                        }
                                    }

                                    Spacer(Modifier.width(2.dp))

                                    val btnBg by animateColorAsState(
                                        when {
                                            showStop || canSend -> palette.sendBtnBg
                                            else -> palette.surface
                                        },
                                        label = "sendBtnBg"
                                    )
                                    val btnFg = if (showStop || canSend) palette.sendBtnFg else palette.inkTertiary
                                    val btnScale by animateFloatAsState(
                                        if (canSend || showStop) 1f else 0.92f,
                                        spring(dampingRatio = 0.7f, stiffness = 500f),
                                        label = "sendScale"
                                    )
                                    Box(
                                        modifier = Modifier
                                            .size(34.dp)
                                            .scale(btnScale)
                                            .clip(CircleShape)
                                            .background(btnBg)
                                            .clickable(
                                                enabled = showStop || canSend,
                                                interactionSource = remember { MutableInteractionSource() },
                                                indication = null
                                            ) {
                                                if (showStop) onStop() else onSend()
                                            },
                                        contentAlignment = Alignment.Center
                                    ) {
                                        Icon(
                                            imageVector = if (showStop) Icons.Rounded.Stop else Icons.Rounded.ArrowUpward,
                                            contentDescription = if (showStop) "Stop" else "Send",
                                            tint = btnFg,
                                            modifier = Modifier.size(18.dp)
                                        )
                                    }
                                }
                            }
                        }
                    }
                }
            }
        }
    }
}

@Composable
private fun LiveWaveformBar(amplitude: Float, modifier: Modifier = Modifier) {
    val palette = LocalFairyPalette.current
    val transition = rememberInfiniteTransition(label = "wave")
    val phase by transition.animateFloat(
        initialValue = 0f,
        targetValue = (2f * PI).toFloat(),
        animationSpec = infiniteRepeatable(
            animation = tween(1400, easing = LinearEasing),
            repeatMode = RepeatMode.Restart
        ),
        label = "wavePhase"
    )

    Row(
        modifier = modifier,
        verticalAlignment = Alignment.CenterVertically,
        horizontalArrangement = Arrangement.spacedBy(3.dp, Alignment.CenterHorizontally)
    ) {
        val bars = 16
        for (i in 0 until bars) {
            val wave = ((sin(phase + i * 0.65f) + 1f) * 0.5f)
            val envelope = 1f - kotlin.math.abs((i - bars / 2f) / (bars / 2f)) * 0.55f
            val level = (0.18f + amplitude * 0.85f * envelope + wave * 0.25f).coerceIn(0.16f, 1f)
            val barH by animateDpAsState(
                targetValue = (level * 28f).dp,
                animationSpec = spring(dampingRatio = 0.72f, stiffness = Spring.StiffnessMediumLow),
                label = "bar$i"
            )
            Box(
                modifier = Modifier
                    .width(3.dp)
                    .height(barH)
                    .clip(RoundedCornerShape(2.dp))
                    .background(palette.accent.copy(alpha = 0.75f + 0.25f * level))
            )
        }
    }
}

/**
 * Returns indices (in the reversed newest-first list order) of every message matching `inChatSearchQuery`.
 * Index 0 is the newest matching message; pressing ↑ steps to older matches (+1), ↓ steps to newer matches (-1).
 */
private fun computeInChatMatchIndices(ui: ChatUiState): List<Int> {
    val q = ui.inChatSearchQuery.trim()
    if (q.isEmpty()) return emptyList()
    return when (ui.target) {
        is ChatTarget.Fairy -> {
            ui.fairyMessages.asReversed().mapIndexedNotNull { idx, msg ->
                if (msg.text.contains(q, ignoreCase = true)) idx else null
            }
        }
        is ChatTarget.Short -> {
            val flat = buildList<String> {
                ui.activeShort?.turns.orEmpty().forEach { t ->
                    add(t.question)
                    add(t.answer)
                }
            }.asReversed()
            flat.mapIndexedNotNull { idx, text ->
                if (text.contains(q, ignoreCase = true)) idx else null
            }
        }
    }
}

private fun effortLabel(raw: String): String = when (raw.lowercase()) {
    "" -> "Default"
    "low" -> "Low"
    "medium" -> "Medium"
    "high" -> "High"
    "xhigh" -> "XHigh"
    "max" -> "Max"
    else -> raw.replaceFirstChar { it.uppercase() }
}

private fun timeGreeting(): String {
    val hour = Calendar.getInstance().get(Calendar.HOUR_OF_DAY)
    return when (hour) {
        in 5..11 -> "Good morning"
        in 12..17 -> "Good afternoon"
        else -> "Good evening"
    }
}
