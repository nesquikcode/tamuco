package dev.gpui.mobile;

import android.app.Activity;
import android.bluetooth.BluetoothAdapter;
import android.bluetooth.BluetoothManager;
import android.content.Context;
import android.content.Intent;
import android.content.pm.PackageManager;
import android.location.LocationManager;
import android.net.Uri;
import android.os.Build;
import android.os.Looper;
import android.provider.Settings;

import java.util.concurrent.TimeUnit;

/**
 * Permission handling helper for the GPUI permission_handler package.
 *
 * <p>Uses a transparent GpuiPickerActivity to handle the permission request
 * callback, since NativeActivity doesn't support onRequestPermissionsResult.</p>
 */
public final class GpuiPermissions {

    /** Status constants matching Rust's PermissionStatus enum. */
    private static final int STATUS_GRANTED = 0;
    private static final int STATUS_DENIED = 1;
    private static final int STATUS_PERMANENTLY_DENIED = 2;
    private static final int STATUS_RESTRICTED = 3;

    private static final int REQUEST_CODE = 9002;

    /** How long a worker waits for the permission dialog before giving up. */
    private static final long REQUEST_TIMEOUT_MS = 5 * 60 * 1000L;

    /**
     * Serializes permission requests: {@link GpuiPermissionActivity} keeps one
     * pending request, so a second worker queues here until the first dialog
     * is answered (or times out) and the static state is cleared.
     */
    private static final Object REQUEST_LOCK = new Object();

    /**
     * Check a single permission.
     *
     * @return 0=granted, 1=denied, 2=permanently_denied
     */
    public static int checkPermission(Activity activity, String permission) {
        if (permission == null || permission.isEmpty()) return STATUS_GRANTED;

        // Special-case: SYSTEM_ALERT_WINDOW
        if ("android.permission.SYSTEM_ALERT_WINDOW".equals(permission)) {
            if (Build.VERSION.SDK_INT >= 23) {
                return Settings.canDrawOverlays(activity) ? STATUS_GRANTED : STATUS_DENIED;
            }
            return STATUS_GRANTED;
        }

        // Special-case: POST_NOTIFICATIONS (API 33+)
        if ("android.permission.POST_NOTIFICATIONS".equals(permission) && Build.VERSION.SDK_INT < 33) {
            return STATUS_GRANTED;
        }

        int result = activity.checkSelfPermission(permission);
        return (result == PackageManager.PERMISSION_GRANTED) ? STATUS_GRANTED : STATUS_DENIED;
    }

    /**
     * Request a single permission.
     *
     * <p>Launches GpuiPermissionActivity to handle the result callback.</p>
     *
     * @return 0=granted, 1=denied, 2=permanently_denied
     */
    public static int requestPermission(Activity activity, String permission) {
        if (permission == null || permission.isEmpty()) return STATUS_GRANTED;

        // Check if already granted
        if (checkPermission(activity, permission) == STATUS_GRANTED) {
            return STATUS_GRANTED;
        }

        // Special-case: SYSTEM_ALERT_WINDOW
        if ("android.permission.SYSTEM_ALERT_WINDOW".equals(permission)) {
            if (Build.VERSION.SDK_INT >= 23) {
                final Intent intent = new Intent(Settings.ACTION_MANAGE_OVERLAY_PERMISSION,
                        Uri.parse("package:" + activity.getPackageName()));
                // Callers are JNI worker threads; Activity launch belongs to
                // the UI thread (same rule as GpuiPathPicker.openFiles).
                activity.runOnUiThread(() -> {
                    try {
                        activity.startActivity(intent);
                    } catch (RuntimeException error) {
                        android.util.Log.e("GpuiPermissions", "overlay settings failed", error);
                    }
                });
                return Settings.canDrawOverlays(activity) ? STATUS_GRANTED : STATUS_DENIED;
            }
            return STATUS_GRANTED;
        }

        return requestViaActivity(activity, new String[]{permission})[0];
    }

    /**
     * Request multiple permissions at once.
     *
     * @param permissions Pipe-separated permission strings.
     * @return Pipe-separated status ints.
     */
    public static String requestPermissions(Activity activity, String permissions) {
        if (permissions == null || permissions.isEmpty()) return "";

        String[] perms = permissions.split("\\|");
        int[] results = requestViaActivity(activity, perms);

        StringBuilder sb = new StringBuilder();
        for (int i = 0; i < results.length; i++) {
            if (i > 0) sb.append("|");
            sb.append(results[i]);
        }
        return sb.toString();
    }

    /**
     * Check if a platform service is enabled.
     *
     * @param serviceType 0=location, 1=bluetooth
     */
    public static boolean isServiceEnabled(Activity activity, int serviceType) {
        switch (serviceType) {
            case 0: // Location
                LocationManager lm = (LocationManager) activity.getSystemService(Context.LOCATION_SERVICE);
                if (lm == null) return false;
                return lm.isProviderEnabled(LocationManager.GPS_PROVIDER)
                        || lm.isProviderEnabled(LocationManager.NETWORK_PROVIDER);
            case 1: // Bluetooth
                BluetoothManager bm = (BluetoothManager) activity.getSystemService(Context.BLUETOOTH_SERVICE);
                if (bm == null) return false;
                BluetoothAdapter adapter = bm.getAdapter();
                return adapter != null && adapter.isEnabled();
            default:
                return false;
        }
    }

    /**
     * Open the app's settings page.
     */
    public static boolean openAppSettings(Activity activity) {
        if (activity == null) return false;
        try {
            final Intent intent = new Intent(Settings.ACTION_APPLICATION_DETAILS_SETTINGS);
            intent.setData(Uri.parse("package:" + activity.getPackageName()));
            intent.addFlags(Intent.FLAG_ACTIVITY_NEW_TASK);
            activity.runOnUiThread(() -> {
                try {
                    activity.startActivity(intent);
                } catch (Exception e) {
                    android.util.Log.e("GpuiPermissions", "openAppSettings failed", e);
                }
            });
            return true;
        } catch (Exception e) {
            android.util.Log.e("GpuiPermissions", "openAppSettings failed", e);
            return false;
        }
    }

    /**
     * Check if rationale should be shown for a permission.
     */
    public static boolean shouldShowRationale(Activity activity, String permission) {
        if (permission == null || permission.isEmpty()) return false;
        return activity.shouldShowRequestPermissionRationale(permission);
    }

    // ── Internal: request via helper Activity ────────────────────────

    private static int[] requestViaActivity(Activity activity, String[] permissions) {
        int[] results = new int[permissions.length];
        if (activity == null) {
            java.util.Arrays.fill(results, STATUS_DENIED);
            return results;
        }

        // Check which permissions are already granted
        boolean allGranted = true;
        for (int i = 0; i < permissions.length; i++) {
            if (checkPermission(activity, permissions[i]) == STATUS_GRANTED) {
                results[i] = STATUS_GRANTED;
            } else {
                results[i] = -1; // needs request
                allGranted = false;
            }
        }

        if (allGranted) return results;

        // Filter to only ungranted permissions
        java.util.List<String> needed = new java.util.ArrayList<>();
        java.util.List<Integer> neededIndices = new java.util.ArrayList<>();
        for (int i = 0; i < permissions.length; i++) {
            if (results[i] == -1) {
                needed.add(permissions[i]);
                neededIndices.add(i);
            }
        }

        String[] neededArray = needed.toArray(new String[0]);

        // The dialog needs the Activity on the UI thread and the caller blocks
        // until the user answers: awaiting the latch on the main thread would
        // deadlock / ANR.
        if (Looper.myLooper() == Looper.getMainLooper()) {
            throw new IllegalStateException("Permission requests must run on a worker thread");
        }

        // Single-flight: GpuiPermissionActivity holds one pending request, so
        // concurrent workers queue here instead of overwriting each other's
        // latch/result state. The bounded await keeps one ignored dialog from
        // wedging every later caller.
        int[] grantResults;
        synchronized (REQUEST_LOCK) {
            GpuiPermissionActivity.Request request =
                    new GpuiPermissionActivity.Request(neededArray);
            if (!GpuiPermissionActivity.install(request)) {
                // Should not happen while REQUEST_LOCK is held; refuse rather
                // than share another request's latch. A zero-filled int[]
                // would read as PERMISSION_GRANTED (0), so every entry must be
                // set to DENIED explicitly.
                grantResults = new int[neededArray.length];
                java.util.Arrays.fill(grantResults, PackageManager.PERMISSION_DENIED);
            } else {
                try {
                    // Launch on the UI thread, like GpuiPathPicker.openFiles:
                    // callers are JNI worker threads.
                    activity.runOnUiThread(() -> {
                        try {
                            Intent intent = new Intent(activity, GpuiPermissionActivity.class);
                            intent.addFlags(Intent.FLAG_ACTIVITY_NEW_TASK);
                            activity.startActivity(intent);
                        } catch (RuntimeException error) {
                            android.util.Log.e("GpuiPermissions",
                                    "startActivity failed, releasing the request", error);
                            // Release the waiter now; results stay denied.
                            request.deliver(null);
                        }
                    });
                    boolean completed = request.latch.await(REQUEST_TIMEOUT_MS, TimeUnit.MILLISECONDS);
                    if (!completed) {
                        android.util.Log.w("GpuiPermissions", "permission request timed out");
                        // Mark the request delivered so a late Activity result
                        // cannot mutate it afterwards.
                        request.deliver(null);
                    }
                } catch (InterruptedException error) {
                    Thread.currentThread().interrupt();
                    request.deliver(null);
                } finally {
                    // Clear the static state on every path: grant, denial,
                    // exception, interrupt or timeout.
                    GpuiPermissionActivity.clear(request);
                }
                grantResults = new int[neededArray.length];
                for (int i = 0; i < grantResults.length; i++) {
                    grantResults[i] = request.status(i);
                }
            }
        }

        // Map results back
        for (int i = 0; i < neededIndices.size(); i++) {
            int idx = neededIndices.get(i);
            int grantResult = grantResults.length > i
                    ? grantResults[i] : PackageManager.PERMISSION_DENIED;
            if (grantResult == PackageManager.PERMISSION_GRANTED) {
                results[idx] = STATUS_GRANTED;
            } else {
                // Check if permanently denied (shouldShowRequestPermissionRationale returns false after denial)
                if (!activity.shouldShowRequestPermissionRationale(neededArray[i])) {
                    results[idx] = STATUS_PERMANENTLY_DENIED;
                } else {
                    results[idx] = STATUS_DENIED;
                }
            }
        }

        return results;
    }

    private GpuiPermissions() {}
}
