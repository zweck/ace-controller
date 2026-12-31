package sh.ace.controller;

import android.Manifest;
import android.annotation.SuppressLint;
import android.app.Activity;
import android.app.Notification;
import android.app.NotificationChannel;
import android.app.NotificationManager;
import android.app.PendingIntent;
import android.content.Context;
import android.content.Intent;
import android.content.SharedPreferences;
import android.content.pm.PackageManager;
import android.graphics.Bitmap;
import android.graphics.BitmapFactory;
import android.net.ConnectivityManager;
import android.net.Network;
import android.net.Uri;
import android.os.Build;
import android.os.Bundle;
import android.os.VibrationEffect;
import android.os.Vibrator;
import android.speech.RecognitionListener;
import android.speech.RecognizerIntent;
import android.speech.SpeechRecognizer;
import android.speech.tts.TextToSpeech;
import android.speech.tts.UtteranceProgressListener;
import android.speech.tts.Voice;
import android.webkit.CookieManager;
import android.view.WindowInsets;
import android.view.WindowManager;
import android.webkit.JavascriptInterface;

import android.webkit.ValueCallback;
import android.webkit.WebChromeClient;
import android.webkit.WebResourceError;
import android.webkit.WebResourceRequest;
import android.webkit.WebSettings;
import android.webkit.WebView;
import android.webkit.WebViewClient;
import android.widget.FrameLayout;
import android.widget.Toast;


import java.io.IOException;
import java.io.OutputStream;
import java.util.ArrayList;
import java.util.Locale;

/**
 * ACE — Native-Enhanced Android Client Activity.
 * Wraps the embedded Prism UI with native Android SpeechRecognizer, TextToSpeech,
 * real-time RMS louver callbacks, haptic alerts, and persistent LAN/Tailscale pairing.
 */
public class AceActivity extends Activity implements TextToSpeech.OnInitListener {
    private static final String PREFS = "ace_prefs";
    private static final String SETUP = "file:///android_asset/connect.html";
    private static final int REQ_RECORD_AUDIO = 401;
    private static final int REQ_POST_NOTIFICATIONS = 402;
    private static final int REQ_FILE_CHOOSER = 403;
    private static final int REQ_SAVE_FILE = 404;
    private ValueCallback<Uri[]> fileChooserCallback;
    private final AceNativeBridge nativeBridge = new AceNativeBridge();
    private volatile FileDownload pendingFile;
    private static final String CHANNEL_COMPLETIONS = "ace_completions";
    protected static final String EXTRA_CHAT_ID = "ace_chat_id";
    private Bitmap cachedLargeIcon;
    private volatile String pendingChatId;

    protected WebView webView;
    private HtmlPreviewDialog htmlPreview;
    private SpeechRecognizer speechRecognizer;
    private WhisperRecognizer whisperRecognizer;
    private boolean usingWhisper;
    private boolean hostSpeech;
    private String audioHost;
    private static final String PREF_STT_ENGINE = "stt_engine";
    private int speechRequest = -1;
    private boolean dictating;
    private TextToSpeech tts;
    private boolean ttsReady = false;
    private volatile float speechRate = 1.04f;
    protected SharedPreferences prefs;
    protected SavedHosts hosts;
    protected volatile String currentHost = "";
    private volatile String suggestedHost;
    private ConnectivityManager.NetworkCallback networkCallback;
    private boolean resumedOnce;

    @SuppressLint({"SetJavaScriptEnabled", "JavascriptInterface"})
    @Override
    protected void onCreate(Bundle savedInstanceState) {
        super.onCreate(savedInstanceState);
        prefs = getSharedPreferences(PREFS, MODE_PRIVATE);
        hosts = new SavedHosts(prefs);

        // Keep the screen awake during active agent supervision.
        getWindow().addFlags(WindowManager.LayoutParams.FLAG_KEEP_SCREEN_ON);

        FrameLayout root = new FrameLayout(this);
        root.setBackgroundColor(getColor(R.color.ace_canvas_bottom));

        webView = new WebView(this);
        webView.setBackgroundColor(getColor(R.color.ace_canvas_bottom));

        WebSettings settings = webView.getSettings();
        settings.setJavaScriptEnabled(true);
        settings.setDomStorageEnabled(true);
        settings.setMediaPlaybackRequiresUserGesture(false);
        settings.setAllowFileAccess(false);
        settings.setAllowContentAccess(false);
        settings.setMixedContentMode(WebSettings.MIXED_CONTENT_NEVER_ALLOW);

        webView.addJavascriptInterface(nativeBridge, "AceNative");

        webView.setWebViewClient(new WebViewClient() {
            @Override public void onPageStarted(WebView view, String url, Bitmap favicon) {
                if (speechRequest != -1) cancelRecognition();
                audioHost = null;
            }

            @Override
            public boolean shouldOverrideUrlLoading(WebView view, WebResourceRequest request) {
                Uri target = request.getUrl();
                if (!request.isForMainFrame() || currentHost.isEmpty()) return true;
                if (request.hasGesture() && !request.isRedirect() && "GET".equals(request.getMethod())) {
                    openWebLink(target);
                    return true;
                }
                return !origin(target).equals(currentHost);
            }

            @Override public void onPageFinished(WebView view, String url) {
                view.clearHistory();
                CookieManager.getInstance().flush();
            }

            @Override
            public void onReceivedError(WebView view, WebResourceRequest request, WebResourceError error) {
                if (request != null && request.isForMainFrame() && !"file".equals(request.getUrl().getScheme())) {
                    if (!currentHost.isEmpty() && origin(request.getUrl()).equals(currentHost)) {
                        loadSetup(currentHost.equals(prefs.getString(SavedHosts.LAST, "")) ? "#offline" : "");
                    }
                }
            }
        });

        webView.setWebChromeClient(new WebChromeClient() {
            @Override
            public boolean onShowFileChooser(
                    WebView view,
                    ValueCallback<Uri[]> callback,
                    FileChooserParams params
            ) {
                if (fileChooserCallback != null) {
                    fileChooserCallback.onReceiveValue(null);
                    fileChooserCallback = null;
                }
                fileChooserCallback = callback;
                try {
                    Intent pick = new Intent(Intent.ACTION_GET_CONTENT);
                    pick.addCategory(Intent.CATEGORY_OPENABLE);
                    pick.setType("*/*");
                    if (params != null && params.getMode() == FileChooserParams.MODE_OPEN_MULTIPLE) {
                        pick.putExtra(Intent.EXTRA_ALLOW_MULTIPLE, true);
                    }
                    startActivityForResult(Intent.createChooser(pick, "Attach files"), REQ_FILE_CHOOSER);
                    return true;
                } catch (Exception e) {
                    fileChooserCallback = null;
                    callback.onReceiveValue(null);
                    return false;
                }
            }
        });

        root.addView(webView, new FrameLayout.LayoutParams(
                FrameLayout.LayoutParams.MATCH_PARENT,
                FrameLayout.LayoutParams.MATCH_PARENT
        ));

        if (Build.VERSION.SDK_INT >= 30) {
            getWindow().setDecorFitsSystemWindows(false);
            root.setOnApplyWindowInsetsListener((v, insets) -> {
                android.graphics.Insets bars = insets.getInsets(WindowInsets.Type.systemBars()
                        | WindowInsets.Type.displayCutout() | WindowInsets.Type.ime());
                v.setPadding(bars.left, bars.top, bars.right, bars.bottom);
                return WindowInsets.CONSUMED;
            });
        }
        setContentView(root);

        tts = new TextToSpeech(this, this);
        ensureNotificationChannel();
        if (Build.VERSION.SDK_INT >= 33
                && checkSelfPermission("android.permission.POST_NOTIFICATIONS") != PackageManager.PERMISSION_GRANTED) {
            requestPermissions(new String[]{"android.permission.POST_NOTIFICATIONS"}, REQ_POST_NOTIFICATIONS);
        }
        if (getIntent() != null && getIntent().hasExtra(EXTRA_CHAT_ID)
                && (getIntent().getData() == null || isSavedTarget(getIntent().getDataString()))) {
            pendingChatId = getIntent().getStringExtra(EXTRA_CHAT_ID);
        }
        handleIntentOrSavedHost(getIntent());
    }

    private void ensureNotificationChannel() {
        if (Build.VERSION.SDK_INT < Build.VERSION_CODES.O) return;
        NotificationManager nm = getSystemService(NotificationManager.class);
        if (nm == null) return;
        NotificationChannel ch = new NotificationChannel(
                CHANNEL_COMPLETIONS,
                "Completion notifications",
                NotificationManager.IMPORTANCE_HIGH
        );
        ch.setDescription("Notifies when an agent finishes or verifies a turn");
        ch.enableVibration(true);
        ch.setLightColor(0xFF54F0F2);
        ch.setLockscreenVisibility(Notification.VISIBILITY_PUBLIC);
        nm.createNotificationChannel(ch);
    }

    protected void postCompletionNotification(String heading, String body, String chatId, boolean failed) {
        if (Build.VERSION.SDK_INT >= 33
                && checkSelfPermission("android.permission.POST_NOTIFICATIONS") != PackageManager.PERMISSION_GRANTED) {
            return;
        }
        NotificationManager nm = getSystemService(NotificationManager.class);
        if (nm == null) return;
        ensureNotificationChannel();

        Intent tap = new Intent(this, getClass());
        tap.setFlags(Intent.FLAG_ACTIVITY_SINGLE_TOP | Intent.FLAG_ACTIVITY_CLEAR_TOP);
        if (currentHost.isEmpty()) return;
        tap.setData(Uri.parse(currentHost));
        if (chatId != null && !chatId.isEmpty()) tap.putExtra(EXTRA_CHAT_ID, chatId);
        int flags = PendingIntent.FLAG_UPDATE_CURRENT
                | (Build.VERSION.SDK_INT >= Build.VERSION_CODES.M ? PendingIntent.FLAG_IMMUTABLE : 0);
        int notifyId = (currentHost + "/" + chatId).hashCode();
        PendingIntent pi = PendingIntent.getActivity(this, notifyId, tap, flags);

        if (cachedLargeIcon == null) {
            cachedLargeIcon = BitmapFactory.decodeResource(getResources(), R.drawable.prism);
        }
        String safeTitle = (heading == null || heading.trim().isEmpty()) ? "ACE · Turn finished" : heading.trim();
        String safeBody = (body == null || body.trim().isEmpty()) ? "Completion action finished." : body.trim();

        Notification.Builder builder = Build.VERSION.SDK_INT >= Build.VERSION_CODES.O
                ? new Notification.Builder(this, CHANNEL_COMPLETIONS)
                : new Notification.Builder(this);
        builder.setSmallIcon(R.drawable.ic_ace_notify)
                .setColor(failed ? 0xFFFF5656 : 0xFF54F0F2)
                .setContentTitle(safeTitle)
                .setContentText(safeBody)
                .setStyle(new Notification.BigTextStyle().bigText(safeBody))
                .setAutoCancel(true)
                .setContentIntent(pi);
        if (cachedLargeIcon != null) builder.setLargeIcon(cachedLargeIcon);
        nm.notify(notifyId, builder.build());
    }

    @Override
    protected void onResume() {
        super.onResume();
        if (resumedOnce) notifyReturn();
        resumedOnce = true;
        ConnectivityManager manager = getSystemService(ConnectivityManager.class);
        if (manager == null) return;
        networkCallback = new ConnectivityManager.NetworkCallback() {
            private Network current = manager.getActiveNetwork();
            @Override public void onLost(Network network) {
                if (network.equals(current)) current = null;
            }
            @Override public void onAvailable(Network network) {
                if (networkCallback == this && !network.equals(current)) notifyReturn();
                current = network;
            }
        };
        manager.registerDefaultNetworkCallback(networkCallback, new android.os.Handler(getMainLooper()));
    }

    private void notifyReturn() {
        evalJs("window.dispatchEvent(new Event('ace-resume'))");
    }

    @Override
    protected void onPause() {
        if (networkCallback != null) {
            getSystemService(ConnectivityManager.class).unregisterNetworkCallback(networkCallback);
            networkCallback = null;
        }
        super.onPause();
    }

    @Override
    protected void onStop() {
        if (htmlPreview != null) htmlPreview.dismiss();
        if (dictating && speechRequest != -1) {
            int id = speechRequest;
            if (hostSpeech && usingWhisper && whisperRecognizer != null) {
                // The WebView may suspend before it can return a host reply.
                whisperRecognizer.finishLocally(id);
            } else {
                cancelRecognition();
                deliverResult(id, "", SpeechRecognizer.ERROR_CLIENT);
            }
        }
        super.onStop();
    }

    @Override
    protected void onNewIntent(Intent intent) {
        super.onNewIntent(intent);
        if (intent != null && intent.hasExtra(EXTRA_CHAT_ID)) {
            if (intent.getData() != null && !intent.getDataString().equals(currentHost)) {
                if (!isSavedTarget(intent.getDataString())) return;
                // A notification from another computer needs a fresh WebView
                // and transport before it can deliver its chat ID.
                finish();
                startActivity(new Intent(this, getClass()).setData(intent.getData())
                        .putExtra(EXTRA_CHAT_ID, intent.getStringExtra(EXTRA_CHAT_ID)));
                return;
            }
            String chatId = intent.getStringExtra(EXTRA_CHAT_ID);
            if (chatId != null && !chatId.isEmpty()) {
                evalJs("window.__aceOpenChat?.(" + org.json.JSONObject.quote(chatId) + ")");
            }
            return;
        }
        handleIntentOrSavedHost(intent);
    }

    protected void handleIntentOrSavedHost(Intent intent) {
        if (intent != null && intent.getBooleanExtra("setup", false)) {
            showSetup();
            return;
        }
        if (intent != null && intent.getData() != null && intent.getData().isHierarchical()) {
            Uri uri = intent.getData();
            if (intent.hasExtra(EXTRA_CHAT_ID) && isSavedTarget(uri.toString())) {
                openHost(uri.toString());
                return;
            }
            if (DirectActivity.isDirect(uri)) {
                suggestedHost = uri.toString();
                showSetup();
                return;
            }
            String urlParam = uri.getQueryParameter("url");
            if (urlParam != null && !urlParam.isEmpty()) {
                String target = origin(Uri.parse(urlParam));
                if (!target.isEmpty() && target.equals(prefs.getString(SavedHosts.LAST, ""))) {
                    openHost(urlParam);
                } else {
                    // A link from another app cannot silently switch the native voice bridge.
                    suggestedHost = urlParam;
                    showSetup();
                }
                return;
            }
        }
        String saved = prefs.getString(SavedHosts.LAST, "");
        if (saved != null && !saved.isEmpty()) {
            openHost(saved);
        } else {
            showSetup();
        }
    }

    private boolean isSavedTarget(String url) {
        return url.equals(hosts.lookup(SavedHosts.id(url)));
    }

    static String origin(Uri uri) {
        if (uri.getHost() == null || uri.getUserInfo() != null ||
                !("http".equals(uri.getScheme()) || "https".equals(uri.getScheme()))) return "";
        return uri.getScheme() + "://" + uri.getEncodedAuthority();
    }

    // Never give external pages access to the WebView's native interfaces.
    protected void openWebLink(Uri url) {
        if (isFinishing() || isDestroyed() || origin(url).isEmpty() || url.getHost().isEmpty()) return;
        try {
            startActivity(new Intent(Intent.ACTION_VIEW, url).addCategory(Intent.CATEGORY_BROWSABLE));
        } catch (android.content.ActivityNotFoundException | SecurityException e) {
            Toast.makeText(this, "No browser available to open this link", Toast.LENGTH_LONG).show();
        }
    }

    protected void showSetup() {
        loadSetup("");
    }

    private void loadSetup(String hash) {
        nativeBridge.discardDownloads();
        currentHost = "";
        enableHostDirectory();
        webView.loadUrl(SETUP + hash);
    }

    protected void enableHostDirectory() {
        webView.addJavascriptInterface(new HostBridge(currentHost), "AceHosts");
    }

    protected void openHost(String value) {
        nativeBridge.discardDownloads();
        Uri uri = Uri.parse(value);
        if (DirectActivity.isDirect(uri)) {
            if (!DirectActivity.valid(uri)) {
                evalJs("offline('Invalid direct pairing link. Create a new link on the computer.')");
                return;
            }
            startActivity(new Intent(this, DirectActivity.class).setData(uri));
            finish();
            return;
        }
        String host = origin(uri);
        if (host.isEmpty()) {
            showSetup();
            return;
        }
        // Only the origin belongs in preferences. Pairing fragments are single-use.
        webView.removeJavascriptInterface("AceHosts");
        currentHost = host;
        String join = uri.getEncodedFragment();
        if (join == null && isSavedTarget(host)) hosts.save(host);
        webView.loadUrl(host + "/" + (join != null && join.startsWith("pair=") ? "#" + join : ""));
    }

    @Override
    protected void onActivityResult(int requestCode, int resultCode, Intent data) {
        if (requestCode == REQ_SAVE_FILE) {
            FileDownload content;
            synchronized (nativeBridge) {
                content = pendingFile;
                pendingFile = null;
            }
            Uri destination = data == null ? null : data.getData();
            if (resultCode != RESULT_OK || destination == null || content == null
                    || !"content".equals(destination.getScheme())) {
                if (content != null) content.close();
                if (resultCode == RESULT_OK)
                    Toast.makeText(this, "Reopen the link to save this file", Toast.LENGTH_LONG).show();
                return;
            }
            new Thread(() -> {
                try (content; OutputStream out = getContentResolver().openOutputStream(destination, "wt")) {
                    if (out == null) throw new IOException();
                    content.copyTo(out);
                } catch (IOException | RuntimeException e) {
                    runOnUiThread(() -> Toast.makeText(this, "Could not save file", Toast.LENGTH_LONG).show());
                    return;
                }
                runOnUiThread(() -> Toast.makeText(this, "File saved", Toast.LENGTH_SHORT).show());
            }, "ACE file save").start();
            return;
        }
        if (requestCode == REQ_FILE_CHOOSER) {
            ValueCallback<Uri[]> cb = fileChooserCallback;
            fileChooserCallback = null;
            if (cb != null) {
                Uri[] uris = null;
                if (resultCode == RESULT_OK && data != null) {
                    if (data.getClipData() != null) {
                        int count = data.getClipData().getItemCount();
                        uris = new Uri[count];
                        for (int i = 0; i < count; i++) {
                            uris[i] = data.getClipData().getItemAt(i).getUri();
                        }
                    } else if (data.getData() != null) {
                        uris = new Uri[]{ data.getData() };
                    }
                }
                cb.onReceiveValue(uris);
            }
            return;
        }
        super.onActivityResult(requestCode, resultCode, data);
    }

    @Override public void onRequestPermissionsResult(int code, String[] names, int[] grants) {
        super.onRequestPermissionsResult(code, names, grants);
        if (code == REQ_RECORD_AUDIO && speechRequest != -1) {
            if (grants.length > 0 && grants[0] == PackageManager.PERMISSION_GRANTED)
                beginRecognition(speechRequest);
            else finishRecognition(speechRequest, "", SpeechRecognizer.ERROR_INSUFFICIENT_PERMISSIONS);
        }
    }

    private void cancelRecognition() {
        speechRequest = -1;
        usingWhisper = false;
        hostSpeech = false;
        if (whisperRecognizer != null) {
            whisperRecognizer.cancel();
        }
        if (speechRecognizer != null) {
            speechRecognizer.cancel();
            speechRecognizer.destroy();
            speechRecognizer = null;
        }
    }

    private String getPreferredSttEngine() {
        String pref = prefs != null ? prefs.getString(PREF_STT_ENGINE, "whisper") : "whisper";
        return "system".equals(pref) ? "system" : "whisper";
    }

    private void deliverResult(int id, String text, int error) {
        deliverResult(id, text, error, 0);
    }

    private void deliverResult(int id, String text, int error, float seconds) {
        if (id == 0 && error != 0) evalJs("window.__aceNativeError?.(" + error + ");");
        evalJs("window.__aceNativeResult?.(" + jsonQuote(text) + "," + id + "," + error + "," + seconds + ");");
    }

    private void finishRecognition(int id, String text, int error) {
        finishRecognition(id, text, error, 0);
    }

    private void finishRecognition(int id, String text, int error, float seconds) {
        if (speechRequest != id) return;
        speechRequest = -1;
        deliverResult(id, text, error, seconds);
    }

    private static String bestMatch(Bundle results) {
        ArrayList<String> matches = results.getStringArrayList(SpeechRecognizer.RESULTS_RECOGNITION);
        return matches != null && !matches.isEmpty() ? matches.get(0) : "";
    }

    private void beginRecognition(int id) {
        if (speechRequest != id) return;
        // Direct runs the APK's own UI. A network-loaded page needs separate
        // permission before it can receive audio, even with mic access granted.
        if (hostSpeech && !(this instanceof DirectActivity) && !currentHost.equals(audioHost)) {
            String host = currentHost;
            String page = webView.getUrl();
            if (host.isEmpty() || page == null || !host.equals(origin(Uri.parse(page)))) {
                finishRecognition(id, "", SpeechRecognizer.ERROR_CLIENT);
                return;
            }
            new android.app.AlertDialog.Builder(this)
                    .setTitle("Use host speech recognition?")
                    .setMessage("Send microphone audio to " + host + " for transcription while this page is open?")
                    .setPositiveButton("Allow", (dialog, which) -> {
                        if (speechRequest == id && host.equals(currentHost)) {
                            audioHost = host;
                            beginRecognition(id);
                        }
                    })
                    .setNegativeButton("Cancel", (dialog, which) ->
                            finishRecognition(id, "", SpeechRecognizer.ERROR_CLIENT))
                    .setOnCancelListener(dialog -> finishRecognition(id, "", SpeechRecognizer.ERROR_CLIENT))
                    .show();
            return;
        }
        if ((hostSpeech || "whisper".equals(getPreferredSttEngine())) && WhisperRecognizer.isAvailable(this)) {
            usingWhisper = true;
            if (whisperRecognizer == null) {
                whisperRecognizer = new WhisperRecognizer(this);
            }
            whisperRecognizer.start(id, dictating, hostSpeech, new WhisperRecognizer.Listener() {
                @Override
                public void onRms(int sessionId, float normalizedRms) {
                    if (speechRequest == sessionId && Float.isFinite(normalizedRms)) {
                        evalJs("window.__aceNativeRms?.(" + normalizedRms + "," + sessionId + ",true);");
                    }
                }

                @Override
                public void onPartial(int sessionId, String text) {
                    if (speechRequest == sessionId) {
                        evalJs("window.__aceNativePartial?.(" + jsonQuote(text) + "," + sessionId + ");");
                    }
                }

                @Override
                public void onHostAudio(int sessionId, int job, String pcm16) {
                    if (hostSpeech && speechRequest == sessionId) {
                        evalJs("window.__aceNativeHostAudio?.('" + pcm16 + "'," + sessionId + "," + job + ");");
                    }
                }

                @Override
                public void onSegment(int sessionId, String text, float seconds) {
                    if (speechRequest == sessionId) {
                        evalJs("window.__aceNativeSegment?.(" + jsonQuote(text) + "," + sessionId + "," + seconds + ");");
                    }
                }

                @Override
                public void onResult(int sessionId, String text, int errorCode, float seconds) {
                    finishRecognition(sessionId, text, errorCode, seconds);
                }
            });
            return;
        }
        if (hostSpeech) {
            finishRecognition(id, "", SpeechRecognizer.ERROR_CLIENT);
            return;
        }
        usingWhisper = false;
        if (speechRecognizer == null) {
            if (!SpeechRecognizer.isRecognitionAvailable(this)) {
                finishRecognition(id, "", SpeechRecognizer.ERROR_CLIENT);
                return;
            }
            speechRecognizer = SpeechRecognizer.createSpeechRecognizer(this);
        }
        speechRecognizer.setRecognitionListener(new RecognitionListener() {
            @Override public void onReadyForSpeech(Bundle params) {}
            @Override public void onBeginningOfSpeech() {}
            @Override public void onBufferReceived(byte[] buffer) {}
            @Override public void onEndOfSpeech() {}
            @Override public void onEvent(int eventType, Bundle params) {}

            @Override
            public void onRmsChanged(float rmsdB) {
                if (speechRequest == id && Float.isFinite(rmsdB))
                    evalJs("window.__aceNativeRms?.(" + rmsdB + "," + id + ");");
            }

            @Override
            public void onPartialResults(Bundle partialResults) {
                if (speechRequest == id)
                    evalJs("window.__aceNativePartial?.(" + jsonQuote(bestMatch(partialResults)) + "," + id + ");");
            }

            @Override
            public void onSegmentResults(Bundle results) {
                if (speechRequest == id)
                    evalJs("window.__aceNativeSegment?.(" + jsonQuote(bestMatch(results)) + "," + id + ");");
            }

            @Override public void onEndOfSegmentedSession() { finishRecognition(id, "", 0); }
            @Override public void onResults(Bundle results) { finishRecognition(id, bestMatch(results), 0); }
            @Override public void onError(int error) { finishRecognition(id, "", error); }
        });

        Intent intent = new Intent(RecognizerIntent.ACTION_RECOGNIZE_SPEECH);
        intent.putExtra(RecognizerIntent.EXTRA_LANGUAGE_MODEL, RecognizerIntent.LANGUAGE_MODEL_FREE_FORM);
        intent.putExtra(RecognizerIntent.EXTRA_PARTIAL_RESULTS, true);
        intent.putExtra(RecognizerIntent.EXTRA_LANGUAGE, Locale.getDefault().toLanguageTag());
        if (dictating && Build.VERSION.SDK_INT >= 33) {
            // Request multiple phrases from one mic capture. The UI also renews
            // single-phrase sessions on services that ignore segmented mode.
            intent.putExtra(RecognizerIntent.EXTRA_SEGMENTED_SESSION,
                    RecognizerIntent.EXTRA_SPEECH_INPUT_MINIMUM_LENGTH_MILLIS);
            intent.putExtra(RecognizerIntent.EXTRA_SPEECH_INPUT_MINIMUM_LENGTH_MILLIS, 60_000);
        }
        try {
            speechRecognizer.startListening(intent);
        } catch (RuntimeException e) {
            finishRecognition(id, "", SpeechRecognizer.ERROR_CLIENT);
        }
    }

    // Android exposes no standard gender field. Prefer an installed female
    // English voice if the engine identifies one, then its UK default.
    private void selectSpeechVoice() {
        java.util.Set<Voice> voices = tts.getVoices();
        Voice best = null;
        if (voices != null) {
            for (Voice voice : voices) {
                java.util.Set<String> features = voice.getFeatures();
                if (!"en".equals(voice.getLocale().getLanguage()) || voice.isNetworkConnectionRequired()
                        || (features != null && features.contains(TextToSpeech.Engine.KEY_FEATURE_NOT_INSTALLED))) continue;
                String name = voice.getName().toLowerCase(Locale.ROOT);
                if (!name.matches(".*\\b(female|emma|samantha|karen|moira|victoria|zira|hazel|susan|ava|kate)\\b.*")
                        && (features == null || !features.contains("female"))) continue;
                if (best == null || Locale.UK.equals(voice.getLocale())) best = voice;
            }
        }
        if (best != null && tts.setVoice(best) == TextToSpeech.SUCCESS) return;
        if (tts.setLanguage(Locale.UK) < TextToSpeech.LANG_AVAILABLE) tts.setLanguage(Locale.US);
    }

    @Override
    public void onInit(int status) {
        if (status == TextToSpeech.SUCCESS) {
            selectSpeechVoice();
            tts.setSpeechRate(speechRate);
            tts.setOnUtteranceProgressListener(new UtteranceProgressListener() {
                @Override public void onStart(String utteranceId) {}
                @Override public void onError(String utteranceId) {
                    evalJs("window.__aceNativeSpeechDone && window.__aceNativeSpeechDone();");
                }
                @Override public void onDone(String utteranceId) {
                    evalJs("window.__aceNativeSpeechDone && window.__aceNativeSpeechDone();");
                }
            });
            ttsReady = true;
        }
    }

    protected void evalJs(final String script) {
        runOnUiThread(() -> {
            if (webView != null) {
                webView.evaluateJavascript(script, null);
            }
        });
    }

    private static String jsonQuote(String s) {
        if (s == null) return "\"\"";
        return "\"" + s.replace("\\", "\\\\")
                .replace("\"", "\\\"")
                .replace("\n", "\\n")
                .replace("\r", "") + "\"";
    }

    @Override
    public void onBackPressed() {
        if (webView == null) {
            super.onBackPressed();
            return;
        }
        webView.evaluateJavascript("window.__aceTaskBack?.() === true", handled -> {
            if ("true".equals(handled) || webView == null || isFinishing()) return;
            if (webView.canGoBack()) webView.goBack();
            else super.onBackPressed();
        });
    }

    @Override
    protected void onDestroy() {
        if (htmlPreview != null) htmlPreview.dismiss();
        nativeBridge.discardDownloads();
        cancelRecognition();
        if (whisperRecognizer != null) {
            whisperRecognizer.shutdown();
            whisperRecognizer = null;
        }
        if (webView != null) {
            android.view.ViewGroup parent = (android.view.ViewGroup) webView.getParent();
            if (parent != null) parent.removeView(webView);
            webView.destroy();
            webView = null;
        }
        if (tts != null) {
            tts.stop();
            tts.shutdown();
        }
        super.onDestroy();
    }

    // Only installed on the APK setup page and the network-blocked Direct UI.
    private final class HostBridge {
        private final String active;
        HostBridge(String active) { this.active = active; }
        @JavascriptInterface public String list() { return hosts.list(active); }
        @JavascriptInterface public boolean rename(String id, String name) { return hosts.rename(id, name); }
        @JavascriptInterface public boolean remove(String id) {
            return !SavedHosts.id(active).equals(id) && hosts.remove(id);
        }
        @JavascriptInterface public void open(String id) {
            runOnUiThread(() -> {
                String url = hosts.lookup(id);
                if (url != null && !isFinishing() && active.equals(currentHost)) openHost(url);
            });
        }
        @JavascriptInterface
        public String getSavedHost() {
            return prefs.getString(SavedHosts.LAST, "");
        }

        @JavascriptInterface
        public String suggestedHost() {
            String suggested = suggestedHost;
            suggestedHost = null;
            return suggested != null ? suggested : "";
        }

        @JavascriptInterface
        public void connectHost(final String url) {
            runOnUiThread(() -> {
                if (webView != null && webView.getUrl() != null && webView.getUrl().startsWith(SETUP)) openHost(url);
            });
        }
    }

    private void launchFilePicker(FileDownload ready) {
        synchronized (nativeBridge) {
            if (pendingFile != ready || isFinishing() || isDestroyed() || currentHost.isEmpty()) {
                if (pendingFile == ready) pendingFile = null;
                ready.close();
                return;
            }
        }
        try {
            startActivityForResult(new Intent(Intent.ACTION_CREATE_DOCUMENT)
                    .addCategory(Intent.CATEGORY_OPENABLE).setType("application/octet-stream")
                    .putExtra(Intent.EXTRA_TITLE, ready.name), REQ_SAVE_FILE);
        } catch (android.content.ActivityNotFoundException | SecurityException e) {
            synchronized (nativeBridge) {
                if (pendingFile == ready) pendingFile = null;
            }
            ready.close();
            Toast.makeText(AceActivity.this, "File picker unavailable", Toast.LENGTH_LONG).show();
        }
    }

    private final class AceNativeBridge {
        @JavascriptInterface public boolean showHtmlPreview(String source) {
            String host = currentHost;
            if (host.isEmpty() || isFinishing() || isDestroyed() ||
                    source == null || source.length() > 12 * 1024 * 1024) return false;
            runOnUiThread(() -> {
                if (isFinishing() || isDestroyed() || !host.equals(currentHost) || htmlPreview != null) return;
                htmlPreview = new HtmlPreviewDialog(AceActivity.this, source);
                htmlPreview.setOnDismissListener(dialog -> htmlPreview = null);
                htmlPreview.show();
            });
            return true;
        }

        // The WebView bridge runs off the UI thread. Only a complete file
        // can be handed to the system picker, which owns the destination URI.
        private FileDownload download;

        synchronized void discardDownload() {
            if (download != null) download.close();
            download = null;
        }

        synchronized void discardDownloads() {
            discardDownload();
            if (pendingFile != null) pendingFile.close();
            pendingFile = null;
        }

        @JavascriptInterface public synchronized String beginFileSave(String name, long size) {
            if (currentHost.isEmpty() || pendingFile != null || isFinishing() || isDestroyed()) return null;
            discardDownload(); // A page reload may have interrupted an earlier transfer.
            try {
                download = new FileDownload(getCacheDir(), name, size);
                return download.id;
            } catch (IOException | RuntimeException e) {
                return null;
            }
        }

        @JavascriptInterface public synchronized boolean appendFileChunk(String id, long offset, String data) {
            if (download == null || !download.id.equals(id)) return false;
            try {
                download.append(offset, data);
                return true;
            } catch (IOException | RuntimeException e) {
                discardDownload();
                return false;
            }
        }

        @JavascriptInterface public synchronized void cancelFileSave(String id) {
            if (download != null && download.id.equals(id)) discardDownload();
        }

        @JavascriptInterface public synchronized boolean finishFileSave(String id) {
            if (download == null || !download.id.equals(id) || !download.complete()
                    || pendingFile != null || currentHost.isEmpty() || isFinishing() || isDestroyed()) {
                return false;
            }
            FileDownload ready = download;
            download = null;
            pendingFile = ready;
            runOnUiThread(() -> launchFilePicker(ready));
            return true;
        }

        // A previous HTTP host may still use the original one-call bridge.
        @JavascriptInterface public void saveFile(String name, String base64) {
            if (base64 == null || base64.length() > 35 * 1024 * 1024) return;
            int size = base64.length() / 4 * 3 - (base64.endsWith("==") ? 2 : base64.endsWith("=") ? 1 : 0);
            String id = beginFileSave(name, size);
            int step = FileDownload.CHUNK / 3 * 4;
            boolean ok = id != null;
            for (int i = 0; ok && i < base64.length(); i += step) {
                ok = appendFileChunk(id, i / 4 * 3, base64.substring(i, Math.min(i + step, base64.length())));
            }
            if (!ok || !finishFileSave(id)) {
                cancelFileSave(id);
                runOnUiThread(() -> Toast.makeText(AceActivity.this, "Could not save file", Toast.LENGTH_LONG).show());
            }
        }

        @JavascriptInterface
        public void switchHost() {
            runOnUiThread(AceActivity.this::showSetup);
        }

        @JavascriptInterface
        public void savePairing() {
            String host = currentHost;
            if (host.startsWith("http://") || host.startsWith("https://")) hosts.save(host);
            CookieManager.getInstance().flush();
        }

        @JavascriptInterface
        public void startListening() {
            startListeningSession(0, false);
        }

        @JavascriptInterface
        public void startListeningSession(int id, boolean draft) {
            startSession(id, draft, false);
        }

        @JavascriptInterface
        public void startHostListeningSession(int id, boolean draft) {
            startSession(id, draft, true);
        }

        @JavascriptInterface
        public void completeHostTranscription(int id, int job, String text, boolean success) {
            runOnUiThread(() -> {
                if (hostSpeech && speechRequest == id && whisperRecognizer != null) {
                    whisperRecognizer.completeHostTranscription(id, job, success ? text : null);
                }
            });
        }

        private void startSession(int id, boolean draft, boolean host) {
            runOnUiThread(() -> {
                if (speechRequest != -1) cancelRecognition();
                speechRequest = id;
                dictating = draft;
                hostSpeech = host;
                if (checkSelfPermission(Manifest.permission.RECORD_AUDIO) != PackageManager.PERMISSION_GRANTED) {
                    requestPermissions(new String[]{Manifest.permission.RECORD_AUDIO}, REQ_RECORD_AUDIO);
                    return;
                }
                beginRecognition(id);
            });
        }

        @JavascriptInterface
        public void cancelListening() {
            runOnUiThread(AceActivity.this::cancelRecognition);
        }

        @JavascriptInterface
        public boolean isWhisperAvailable() {
            return WhisperRecognizer.isAvailable(AceActivity.this);
        }

        @JavascriptInterface
        public String getSttEngine() {
            return getPreferredSttEngine();
        }

        @JavascriptInterface
        public boolean hasSttEnginePreference() {
            return prefs != null && prefs.contains(PREF_STT_ENGINE);
        }

        @JavascriptInterface
        public void setSttEngine(final String engine) {
            String next = "system".equals(engine) ? "system" : "whisper";
            if (prefs != null) {
                prefs.edit().putString(PREF_STT_ENGINE, next).apply();
            }
        }

        @JavascriptInterface
        public void stopListening() {
            runOnUiThread(() -> {
                if (speechRequest == -1) return;
                if (usingWhisper && whisperRecognizer != null) whisperRecognizer.stop(speechRequest);
                else if (speechRecognizer != null) speechRecognizer.stopListening();
                else finishRecognition(speechRequest, "", 0);
            });
        }

        @JavascriptInterface
        public void speak(final String text) {
            runOnUiThread(() -> {
                if (ttsReady && tts != null && text != null && !text.trim().isEmpty()) {
                    int maxLen = Math.max(1000, Math.min(3600, TextToSpeech.getMaxSpeechInputLength() - 100));
                    String clipped = text.trim();
                    if (clipped.length() > maxLen) clipped = clipped.substring(0, maxLen);
                    tts.speak(clipped, TextToSpeech.QUEUE_FLUSH, null, "ace-" + System.currentTimeMillis());
                } else {
                    evalJs("window.__aceNativeSpeechDone && window.__aceNativeSpeechDone();");
                }
            });
        }

        @JavascriptInterface
        public void setSpeechRate(final float rate) {
            float clamped = Math.max(0.5f, Math.min(2.0f, rate));
            speechRate = clamped;
            runOnUiThread(() -> {
                if (ttsReady && tts != null) tts.setSpeechRate(clamped);
            });
        }

        @JavascriptInterface
        public void stopSpeaking() {
            runOnUiThread(() -> {
                if (tts != null) tts.stop();
            });
        }

        @JavascriptInterface
        public void notifyCompletion(final String heading, final String body, final String chatId, final boolean failed) {
            runOnUiThread(() -> postCompletionNotification(heading, body, chatId, failed));
        }

        @JavascriptInterface
        public String consumePendingChat() {
            String id = pendingChatId;
            pendingChatId = null;
            return id != null ? id : "";
        }

        @JavascriptInterface
        public void haptic(final String kind) {
            runOnUiThread(() -> {
                Vibrator v = (Vibrator) getSystemService(Context.VIBRATOR_SERVICE);
                if (v == null || !v.hasVibrator()) return;
                if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.O) {
                    if ("alert".equals(kind)) {
                        v.vibrate(VibrationEffect.createWaveform(new long[]{0, 90, 50, 120}, -1));
                    } else {
                        v.vibrate(VibrationEffect.createOneShot(28, VibrationEffect.DEFAULT_AMPLITUDE));
                    }
                }
            });
        }
    }
}
