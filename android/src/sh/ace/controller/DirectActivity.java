package sh.ace.controller;

import android.content.Intent;
import android.net.Uri;
import android.webkit.JavascriptInterface;
import android.webkit.WebViewClient;
import android.webkit.WebResourceRequest;
import android.webkit.WebResourceResponse;
import android.webkit.WebView;
import java.io.ByteArrayInputStream;
import java.io.IOException;
import java.io.InputStream;
import java.util.concurrent.ArrayBlockingQueue;
import java.util.concurrent.atomic.AtomicBoolean;
import org.json.JSONObject;

/** Dedicated WebView for direct connections. Only APK assets may run code
 * here. The device secret stays in the native client, outside the JS bridge. */
public final class DirectActivity extends AceActivity {
    private volatile boolean stopped, usingLocal;
    private volatile DirectTransport session;
    private final AtomicBoolean connecting = new AtomicBoolean();
    private volatile ArrayBlockingQueue<String> outgoing;
    private String endpoint, local, pin, invite, secret, originHost;
    private Uri saved;

    static boolean isDirect(Uri uri) {
        return "ace".equals(uri.getScheme()) && "direct".equals(uri.getEncodedAuthority());
    }
    static boolean valid(Uri uri) {
        try {
            DirectTransport.address(uri.getQueryParameter("endpoint"));
            String local = uri.getQueryParameter("local");
            if (local != null) DirectTransport.address(local);
            String fragment = uri.getFragment();
            return isDirect(uri) && uri.getQueryParameter("pin").matches("[a-f0-9]{64}") &&
                    (fragment == null || fragment.matches("pair=[0-9a-f]{48}"));
        } catch (RuntimeException invalid) { return false; }
    }

    static Uri clean(Uri uri) {
        Uri.Builder saved = new Uri.Builder().scheme("ace").authority("direct")
                .appendQueryParameter("endpoint", uri.getQueryParameter("endpoint"))
                .appendQueryParameter("pin", uri.getQueryParameter("pin"));
        String local = uri.getQueryParameter("local");
        if (local != null) saved.appendQueryParameter("local", local);
        return saved.build();
    }

    @Override protected void handleIntentOrSavedHost(Intent intent) {
        Uri uri = intent.getData();
        if (!valid(uri)) { showSetup(); return; }
        pin = uri.getQueryParameter("pin");
        endpoint = uri.getQueryParameter("endpoint");
        local = uri.getQueryParameter("local");
        saved = clean(uri);
        currentHost = saved.toString();
        invite = uri.getFragment() == null ? null : uri.getFragment().substring(5);
        secret = prefs.getString("direct." + pin, null);
        if (secret == null || invite != null) secret = DirectTransport.deviceSecret();
        originHost = pin.substring(0, 32) + ".ace.invalid";
        webView.getSettings().setBlockNetworkLoads(true);
        webView.setWebViewClient(new WebViewClient() {
            @Override public boolean shouldOverrideUrlLoading(WebView v, WebResourceRequest r) { return true; }
            @Override public WebResourceResponse shouldInterceptRequest(WebView v, WebResourceRequest r) {
                Uri u = r.getUrl();
                String path = u.getPath();
                if ("https".equals(u.getScheme()) && originHost.equals(u.getEncodedAuthority()) &&
                        path != null && path.matches("/(vendor/)?[a-zA-Z0-9_.-]*") && !path.contains("..")) {
                    try {
                        if (path.equals("/")) path = "/index.html";
                        String type = path.endsWith(".js") ? "application/javascript" :
                            path.endsWith(".css") ? "text/css" : path.endsWith(".jpg") ? "image/jpeg" :
                            path.endsWith(".png") ? "image/png" : path.endsWith(".svg") ? "image/svg+xml" :
                            path.endsWith(".json") ? "application/json" : "text/html";
                        InputStream stream = path.equals("/prism.jpg") ? getResources().openRawResource(R.drawable.prism)
                            : getAssets().open("ui" + path);
                        return new WebResourceResponse(type, type.startsWith("image/") ? null : "utf-8", stream);
                    } catch (IOException ignored) {}
                }
                return new WebResourceResponse("text/plain","utf-8",404,"Not found",null,new ByteArrayInputStream(new byte[0]));
            }
        });
        webView.addJavascriptInterface(new Link(), "AceDirect");
        enableHostDirectory();
        webView.loadUrl("https://" + originHost + "/");
    }

    @Override protected void showSetup() {
        stopped = true;
        closeSession();
        startActivity(new Intent(this, AceActivity.class).putExtra("setup", true));
        finish();
    }

    @Override protected void openHost(String value) {
        stopped = true;
        closeSession();
        if (isDirect(Uri.parse(value))) {
            super.openHost(value);
        } else {
            hosts.save(value);
            startActivity(new Intent(this, AceActivity.class));
            finish();
        }
    }
    private void emit(String payload) {
        if (!stopped) evalJs("window.__aceDirect?.(" + JSONObject.quote(payload) + ")");
    }

    private void maybeNotifyDirectEvent(String payload) {
        if (payload == null) return;
        boolean isFinished = payload.contains("\"chat_finished\"") && payload.contains("\"turn_done\":true");
        boolean isReminder = payload.contains("\"chat_assumed_intent_reminder\"");
        boolean isPermission = payload.contains("\"chat_permissions_changed\"");
        boolean isSubagentApproval = payload.contains("\"chat_subagent_approval_requested\"");
        if (!isFinished && !isReminder && !isPermission && !isSubagentApproval) return;
        try {
            JSONObject evt = new JSONObject(payload);
            String type = evt.optString("type");
            if ("chat_permissions_changed".equals(type) && evt.optBoolean("requested", false)) {
                postCompletionNotification("ACE · Permission needed",
                        "Open ACE to review an Antigravity request.", evt.optString("chat_id", ""), false);
                return;
            }
            String chatId = evt.optString("chat_id", "");
            String taskId = evt.optString("task_id", "");
            String destination = taskId.isEmpty() ? chatId : chatId + "#" + taskId;
            if ("chat_subagent_approval_requested".equals(type)) {
                boolean isScreenHandoff = "Screen handoff".equals(evt.optString("summary", ""));
                String prefix = isScreenHandoff ? "ACE · Screen handoff" : "ACE · Approval needed";
                String chatTitle = evt.optString("chat_title", "").trim();
                String heading = chatTitle.isEmpty() ? prefix : (prefix + " · " + chatTitle);
                String approvalTitle = evt.optString("title", "").trim();
                String body = isScreenHandoff
                        ? (approvalTitle.isEmpty()
                                ? "Tap Take control to interact with your host screen."
                                : approvalTitle)
                        : (approvalTitle.isEmpty()
                                ? "A running subagent is waiting for your approval."
                                : ("Subagent waiting: " + approvalTitle));
                postCompletionNotification(heading, body, destination, false);
                return;
            }
            if ("chat_assumed_intent_reminder".equals(type)) {
                int mins = Math.max(1, evt.optInt("minutes_left", 5));
                String prefix = "ACE · Auto-proceeding in " + mins + "m";
                String title = evt.optString("title", "").trim();
                String heading = title.isEmpty() ? prefix : (prefix + " · " + title);
                String summary = evt.optString("summary", "").trim();
                if (summary.isEmpty()) summary = "Agent's recommended option";
                String body = "Recommended: " + summary + " — open ACE to reply or cancel.";
                postCompletionNotification(heading, body, destination, false);
                return;
            }
            if (!"chat_finished".equals(type) || !evt.optBoolean("turn_done", false)) return;
            String status = evt.optString("status", "");
            if ("stopped".equals(status)) return;
            String verdict = evt.optString("failure_verdict", "");
            boolean confirmedFailure = "confirmed_failure".equals(verdict);
            boolean falseNegative = "false_negative".equals(verdict);
            boolean failed = "failed".equals(status) || confirmedFailure;
            boolean isCheck = evt.optBoolean("is_check", false);
            boolean requiresApproval = evt.optBoolean("requires_approval", false);
            boolean needsInput = evt.optBoolean("needs_input", false);
            String prefix = "failed".equals(status)
                    ? "ACE · Turn failed"
                    : confirmedFailure
                            ? "ACE · Failure confirmed"
                            : requiresApproval
                                    ? "ACE · Approval needed"
                                    : needsInput
                                            ? "ACE · Input needed"
                                            : falseNegative
                                                    ? "ACE · False negative cleared"
                                                    : isCheck ? "ACE · Check finished"
                                                    : (!taskId.isEmpty() ? "ACE · Task finished" : "ACE · Reply ready");
            String title = evt.optString("title", "").trim();
            String heading = title.isEmpty() ? prefix : (prefix + " · " + title);
            String summary = evt.optString("summary", "").trim();
            if (summary.isEmpty()) summary = failed ? "Turn failed — open ACE for details." : "Completion action finished.";
            postCompletionNotification(heading, summary, destination, failed);
        } catch (Exception ignored) {}
    }

    private DirectTransport dial() throws Exception {
        usingLocal = false;
        try {
            return DirectTransport.connect(endpoint, pin, secret, invite);
        } catch (DirectTransport.Denied | DirectTransport.IdentityChanged e) {
            throw e;
        } catch (IOException e) {
            if (local == null || stopped) throw e;
            usingLocal = true;
            return DirectTransport.connect(local, pin, secret, invite);
        }
    }

    private void runSession() {
        String reason = "offline";
        Thread sender = null;
        try (DirectTransport current = dial()) {
            if (stopped) return;
            invite = null;
            runOnUiThread(() -> {
                if (!stopped && !isFinishing()) {
                    hosts.saveDirect(currentHost, pin, secret);
                    getIntent().setData(saved);
                }
            });
            // A writer left over from a lost link must never consume the next
            // session's requests. Queued mutations are never replayed.
            ArrayBlockingQueue<String> queue = new ArrayBlockingQueue<>(32);
            outgoing = queue;
            session = current;
            sender = new Thread(() -> {
                try {
                    while (!stopped && session == current) current.write(queue.take());
                } catch (InterruptedException | IOException end) {
                    try { current.close(); } catch (IOException ignored) {}
                }
            }, "ACE direct writer");
            sender.start();
            emit("ready");
            while (!stopped) {
                String line = current.read();
                maybeNotifyDirectEvent(line);
                emit(line);
            }
        } catch (DirectTransport.Denied e) {
            reason = "denied";
        } catch (DirectTransport.IdentityChanged e) {
            reason = "identity";
        } catch (Exception e) {
            reason = "offline";
        } finally {
            session = null;
            outgoing = null;
            if (sender != null) sender.interrupt();
            connecting.set(false);
            if (!stopped) emit(reason);
        }
    }
    private void closeSession() {
        DirectTransport current = session;
        if (current != null) new Thread(() -> {
            try { current.close(); } catch (IOException ignored) {}
        }, "ACE direct close").start();
    }
    @Override protected void onDestroy() {
        stopped = true;
        closeSession();
        super.onDestroy();
    }
    private final class Link {
        // Direct blocks all WebView network loads, including link navigation.
        @JavascriptInterface public void openWebLink(String url) {
            if (url != null) runOnUiThread(() -> {
                if (!stopped) DirectActivity.this.openWebLink(Uri.parse(url));
            });
        }

        @JavascriptInterface public void connect() {
            if (!stopped && connecting.compareAndSet(false,true))
                new Thread(DirectActivity.this::runSession, "ACE direct reader").start();
        }
        @JavascriptInterface public void disconnect() {
            closeSession();
        }
        @JavascriptInterface public boolean send(String request) {
            ArrayBlockingQueue<String> queue = outgoing;
            return !stopped && queue != null && request.length() <= 512 * 1024 && queue.offer(request);
        }
        @JavascriptInterface public String host() { return usingLocal ? local : endpoint; }
        @JavascriptInterface public boolean isLocal() { return usingLocal; }
    }
}
