package org.rustrgb.cinemasync;

import android.app.Activity;
import android.content.Intent;
import android.os.Bundle;
import android.provider.Settings;
import android.widget.Button;
import android.widget.EditText;
import android.widget.LinearLayout;
import android.widget.TextView;

public final class MainActivity extends Activity {
    @Override public void onCreate(Bundle saved) {
        super.onCreate(saved);
        LinearLayout panel = new LinearLayout(this);
        panel.setOrientation(LinearLayout.VERTICAL);
        panel.setPadding(48, 48, 48, 48);
        TextView instructions = new TextView(this);
        instructions.setText("Cinema Sync Timing\nEnter your Cinema Sync server URL and grant notification access. Then return to Plex and play a movie.");
        panel.addView(instructions);
        EditText server = new EditText(this);
        server.setSingleLine(true);
        server.setHint("http://SERVER-IP:8880");
        server.setText(getSharedPreferences("timing", MODE_PRIVATE).getString("server", ""));
        panel.addView(server);
        TextView status = new TextView(this);
        panel.addView(status);
        Button save = new Button(this);
        save.setText("Save server");
        save.setOnClickListener(v -> {
            try {
                String url = PlexTimingService.endpoint(server.getText().toString()).toString();
                getSharedPreferences("timing", MODE_PRIVATE).edit().putString("server", url).apply();
                status.setText("Server saved");
            } catch (IllegalArgumentException e) {
                status.setText("Enter an HTTP or HTTPS server URL including its port.");
            }
        });
        panel.addView(save);
        Button permission = new Button(this);
        permission.setText("Open notification access");
        permission.setOnClickListener(v -> {
            try {
                startActivity(new Intent(Settings.ACTION_NOTIFICATION_LISTENER_SETTINGS));
            } catch (android.content.ActivityNotFoundException e) {
                status.setText("This Fire OS build has no notification access screen. Grant access with ADB.");
            }
        });
        panel.addView(permission);
        setContentView(panel);
    }
}
