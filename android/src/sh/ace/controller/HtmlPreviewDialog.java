package sh.ace.controller;

import android.annotation.SuppressLint;
import android.app.Activity;
import android.app.Dialog;
import android.net.Uri;
import android.view.Gravity;
import android.view.ViewGroup;
import android.webkit.WebMessage;
import android.webkit.WebResourceRequest;
import android.webkit.WebResourceResponse;
import android.webkit.WebSettings;
import android.webkit.WebView;
import android.webkit.WebViewClient;
import android.widget.Button;
import android.widget.LinearLayout;
import android.widget.TextView;
import java.io.ByteArrayInputStream;
import java.io.IOException;

import static android.view.ViewGroup.LayoutParams.MATCH_PARENT;
import static android.view.ViewGroup.LayoutParams.WRAP_CONTENT;

/** Scripted HTML must never share a WebView with ACE's JavascriptInterfaces. */
final class HtmlPreviewDialog extends Dialog {
    private static final Uri ORIGIN = Uri.parse("https://preview.ace.invalid");
    private static final String PAGE = ORIGIN + "/preview-runner.html";
    private WebView preview;

    @SuppressLint("SetJavaScriptEnabled")
    HtmlPreviewDialog(Activity activity, String source) {
        super(activity, R.style.Theme_AceObsidian);
        LinearLayout column = new LinearLayout(activity);
        column.setOrientation(LinearLayout.VERTICAL);
        column.setFitsSystemWindows(true);
        LinearLayout bar = new LinearLayout(activity);
        bar.setGravity(Gravity.CENTER_VERTICAL);
        int pad = Math.round(12 * activity.getResources().getDisplayMetrics().density);
        bar.setPadding(pad, 0, pad, 0);
        TextView title = new TextView(activity);
        title.setText("HTML preview");
        bar.addView(title, new LinearLayout.LayoutParams(0, WRAP_CONTENT, 1));
        Button stop = new Button(activity);
        stop.setText("Stop scripts");
        stop.setOnClickListener(v -> dismiss());
        bar.addView(stop);
        column.addView(bar, MATCH_PARENT, WRAP_CONTENT);

        preview = new WebView(activity);
        WebSettings settings = preview.getSettings();
        settings.setAllowFileAccess(false);
        settings.setAllowContentAccess(false);
        settings.setBlockNetworkLoads(true);
        settings.setCacheMode(WebSettings.LOAD_NO_CACHE);
        settings.setJavaScriptEnabled(true);
        preview.setWebViewClient(new WebViewClient() {
            private boolean sent;

            @Override public boolean shouldOverrideUrlLoading(WebView view, WebResourceRequest request) {
                return request.isForMainFrame() || !"about:srcdoc".equals(request.getUrl().toString());
            }

            @Override public WebResourceResponse shouldInterceptRequest(WebView view, WebResourceRequest request) {
                if (request.isForMainFrame() && PAGE.equals(request.getUrl().toString())) {
                    try {
                        return new WebResourceResponse("text/html", "utf-8",
                                activity.getAssets().open("ui/preview-runner.html"));
                    } catch (IOException ignored) {}
                }
                return new WebResourceResponse("text/plain", "utf-8", 403, "Blocked",
                        null, new ByteArrayInputStream(new byte[0]));
            }

            @Override public void onPageFinished(WebView view, String url) {
                if (!sent && view == preview && PAGE.equals(url)) {
                    sent = true;
                    view.postWebMessage(new WebMessage(source), ORIGIN);
                }
            }
        });
        column.addView(preview, new LinearLayout.LayoutParams(MATCH_PARENT, 0, 1));
        setContentView(column);
        preview.loadUrl(PAGE);
    }

    @Override public void dismiss() {
        super.dismiss();
        if (preview == null) return;
        ViewGroup parent = (ViewGroup) preview.getParent();
        if (parent != null) parent.removeView(preview);
        preview.destroy();
        preview = null;
    }
}
