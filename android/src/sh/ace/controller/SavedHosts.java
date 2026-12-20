package sh.ace.controller;

import android.content.SharedPreferences;
import android.net.Uri;
import java.util.Map;
import org.json.JSONArray;
import org.json.JSONException;
import org.json.JSONObject;

/** Device-local shortcuts. The active URL remains readable by older builds.
 * Direct connections keep their identity when their network address changes. */
final class SavedHosts {
    static final String LAST = "daemon_url";
    private static final String URL = "host.url.";
    private static final String NAME = "host.name.";
    private final SharedPreferences prefs;

    SavedHosts(SharedPreferences prefs) {
        this.prefs = prefs;
        String last = prefs.getString(LAST, "");
        if (!last.isEmpty() && !prefs.contains(URL + id(last))) {
            Uri uri = Uri.parse(last);
            if (DirectActivity.valid(uri)) save(DirectActivity.clean(uri).toString());
            else if (!AceActivity.origin(uri).isEmpty()) save(AceActivity.origin(uri));
        }
    }

    static String id(String url) {
        Uri uri = Uri.parse(url);
        return DirectActivity.isDirect(uri) ? uri.getQueryParameter("pin") : url;
    }

    void save(String url) {
        prefs.edit().putString(LAST, url).putString(URL + id(url), url).apply();
    }

    void saveDirect(String url, String pin, String secret) {
        prefs.edit().putString(LAST, url).putString(URL + pin, url)
                .putString("direct." + pin, secret).apply();
    }

    String lookup(String id) {
        return prefs.getString(URL + id, null);
    }

    boolean rename(String id, String name) {
        if (lookup(id) == null || name == null || name.length() > 64) return false;
        prefs.edit().putString(NAME + id, name.trim()).apply();
        return true;
    }

    boolean remove(String id) {
        String url = lookup(id);
        if (url == null) return false;
        SharedPreferences.Editor edit = prefs.edit().remove(URL + id).remove(NAME + id);
        if (url.equals(prefs.getString(LAST, ""))) edit.remove(LAST);
        edit.apply();
        return true;
    }

    String list(String current) {
        JSONArray rows = new JSONArray();
        // Include an offline/pending Direct session without committing it as
        // the last successful pairing, even if the previous host is reachable.
        Map<String, ?> values = prefs.getAll();
        String active = id(current);
        try {
            for (String key : values.keySet()) {
                if (!key.startsWith(URL)) continue;
                String id = key.substring(URL.length());
                if (id.equals(active)) continue;
                rows.put(row(id, (String) values.get(key), false));
            }
            if (!current.isEmpty()) rows.put(row(active, current, true));
        } catch (JSONException impossible) {
            throw new IllegalStateException(impossible);
        }
        return rows.toString();
    }

    private JSONObject row(String id, String url, boolean current) throws JSONException {
        Uri uri = Uri.parse(url);
        boolean direct = DirectActivity.isDirect(uri);
        return new JSONObject().put("id", id).put("direct", direct).put("current", current)
                .put("pending", lookup(id) == null)
                .put("address", direct ? uri.getQueryParameter("endpoint") : url)
                .put("name", prefs.getString(NAME + id, ""));
    }
}
