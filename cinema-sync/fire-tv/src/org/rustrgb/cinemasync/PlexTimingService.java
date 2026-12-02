package org.rustrgb.cinemasync;

import android.content.ComponentName;
import android.content.Context;
import android.media.MediaMetadata;
import android.media.session.MediaController;
import android.media.session.MediaSessionManager;
import android.media.session.PlaybackState;
import android.os.SystemClock;
import android.service.notification.NotificationListenerService;
import android.util.Log;
import java.net.HttpURLConnection;
import java.net.URI;
import java.nio.charset.StandardCharsets;
import java.util.concurrent.Executors;
import java.util.concurrent.ScheduledExecutorService;
import java.util.concurrent.TimeUnit;
import org.json.JSONObject;

public final class PlexTimingService extends NotificationListenerService {
    private static final String PLEX = "com.plexapp.android";
    private ScheduledExecutorService worker;

    @Override public synchronized void onListenerConnected() {
        if (worker != null) return;
        worker = Executors.newSingleThreadScheduledExecutor();
        worker.scheduleWithFixedDelay(this::report, 0, 500, TimeUnit.MILLISECONDS);
    }

    public synchronized void onListenerDisconnected() { stopWorker(); }
    @Override public synchronized void onDestroy() { stopWorker(); super.onDestroy(); }

    private void stopWorker() {
        if (worker != null) worker.shutdownNow();
        worker = null;
    }

    static URI endpoint(String server) {
        URI uri = URI.create(server.trim());
        if (!("http".equals(uri.getScheme()) || "https".equals(uri.getScheme()))
                || uri.getHost() == null || uri.getUserInfo() != null
                || uri.getQuery() != null || uri.getFragment() != null
                || !("".equals(uri.getPath()) || "/".equals(uri.getPath()))) {
            throw new IllegalArgumentException("Invalid server URL");
        }
        return uri.resolve("/");
    }

    private void report() {
        String server = getSharedPreferences("timing", MODE_PRIVATE).getString("server", "");
        if (server.isEmpty()) return;
        HttpURLConnection connection = null;
        try {
            MediaSessionManager manager = (MediaSessionManager) getSystemService(Context.MEDIA_SESSION_SERVICE);
            ComponentName listener = new ComponentName(this, PlexTimingService.class);
            for (MediaController controller : manager.getActiveSessions(listener)) {
                if (!PLEX.equals(controller.getPackageName())) continue;
                PlaybackState state = controller.getPlaybackState();
                MediaMetadata metadata = controller.getMetadata();
                if (state == null || metadata == null || state.getState() != PlaybackState.STATE_PLAYING
                        || state.getPosition() < 0 || state.getLastPositionUpdateTime() <= 0
                        || Math.abs(state.getPlaybackSpeed() - 1f) > 0.01f) continue;
                String title = metadata.getString(MediaMetadata.METADATA_KEY_TITLE);
                if (title == null || title.trim().isEmpty()) continue;
                long age = Math.max(0, SystemClock.elapsedRealtime() - state.getLastPositionUpdateTime());
                byte[] payload = new JSONObject().put("title", title)
                    .put("position_ms", state.getPosition() + age)
                    .put("duration_ms", metadata.getLong(MediaMetadata.METADATA_KEY_DURATION))
                    .put("anchor_age_ms", age).toString().getBytes(StandardCharsets.UTF_8);
                connection = (HttpURLConnection) endpoint(server).resolve("/api/fire-tv/timing").toURL().openConnection();
                connection.setConnectTimeout(750);
                connection.setReadTimeout(750);
                connection.setInstanceFollowRedirects(false);
                connection.setRequestMethod("POST");
                connection.setRequestProperty("Content-Type", "application/json");
                connection.setDoOutput(true);
                connection.setFixedLengthStreamingMode(payload.length);
                try (java.io.OutputStream output = connection.getOutputStream()) { output.write(payload); }
                int code = connection.getResponseCode();
                if (code != 204) Log.d("CinemaSyncTiming", "Timing endpoint returned " + code);
                return;
            }
        } catch (Exception error) {
            Log.d("CinemaSyncTiming", "Timing sample unavailable", error);
        } finally {
            if (connection != null) connection.disconnect();
        }
    }
}
