package dev.gpui.mobile;

import android.app.Activity;
import android.content.pm.PackageManager;
import android.os.Bundle;

import java.util.UUID;
import java.util.concurrent.CountDownLatch;
import java.util.concurrent.atomic.AtomicBoolean;
import java.util.concurrent.atomic.AtomicIntegerArray;

/**
 * Transparent helper Activity for handling runtime permission requests.
 *
 * <p>NativeActivity does not receive onRequestPermissionsResult callbacks,
 * so this lightweight Activity is used as a proxy.</p>
 *
 * <p>Handles process death: if the process is killed while the permission
 * dialog is showing, the recreated Activity gracefully finishes without
 * crashing.</p>
 *
 * <p>Only one request can be pending at a time. The pending {@link Request}
 * is installed by {@link GpuiPermissions} before the Activity is started and
 * cleared by the caller when it stops waiting; each Activity instance
 * captures its own request in {@link #onCreate}, so a stale or late result
 * from an older Activity can never release a newer request's latch.</p>
 */
public class GpuiPermissionActivity extends Activity {

    private static final int PERMISSION_REQUEST_CODE = 9002;
    private static final String KEY_WAITING = "gpui_waiting_for_permission";
    private static final String KEY_REQUEST_ID = "gpui_permission_request_id";

    /**
     * One pending permission request. The worker thread blocks on
     * {@link #latch} and reads {@link #results} after it is released; the
     * result can be delivered at most once and only by the Activity that
     * owns this instance.
     */
    static final class Request {
        /** Unique id used to re-attach after a configuration change. */
        final String id = UUID.randomUUID().toString();
        final CountDownLatch latch = new CountDownLatch(1);
        final String[] permissions;
        final AtomicIntegerArray results;
        private final AtomicBoolean delivered = new AtomicBoolean();

        Request(String[] permissions) {
            this.permissions = permissions.clone();
            this.results = new AtomicIntegerArray(permissions.length);
            // Default to denied: a timeout, a back press or a failed launch
            // must never look like a grant.
            for (int i = 0; i < permissions.length; i++) {
                this.results.set(i, PackageManager.PERMISSION_DENIED);
            }
        }

        /**
         * Stores {@code grantResults} and releases the waiter. Returns
         * {@code false} when the request was already completed (timeout,
         * back press, duplicate callback).
         */
        boolean deliver(int[] grantResults) {
            if (!delivered.compareAndSet(false, true)) return false;
            if (grantResults != null) {
                for (int i = 0; i < grantResults.length && i < results.length(); i++) {
                    results.set(i, grantResults[i]);
                }
            }
            latch.countDown();
            return true;
        }

        int status(int index) {
            if (index < 0 || index >= results.length()) {
                return PackageManager.PERMISSION_DENIED;
            }
            return results.get(index);
        }
    }

    /** Guards {@link #sRequest}; never held while waiting on a latch. */
    private static final Object sLock = new Object();
    /** The single pending request, or {@code null}. */
    private static Request sRequest;

    /** Installs {@code request} as the pending one; fails if another is live. */
    static boolean install(Request request) {
        synchronized (sLock) {
            if (sRequest != null) return false;
            sRequest = request;
            return true;
        }
    }

    /** The currently installed request, or {@code null}. */
    static Request current() {
        synchronized (sLock) {
            return sRequest;
        }
    }

    /** Clears the pending request only when it is still {@code request}. */
    static void clear(Request request) {
        synchronized (sLock) {
            if (sRequest == request) sRequest = null;
        }
    }

    /** Whether we are waiting for a permission result. */
    private boolean mWaitingForResult = false;
    /** Request owned by this Activity instance; null after process death. */
    private Request mRequest;

    @Override
    protected void onCreate(Bundle savedInstanceState) {
        super.onCreate(savedInstanceState);

        if (savedInstanceState != null && savedInstanceState.getBoolean(KEY_WAITING, false)) {
            // Recreated while the dialog was up. If the process survived (a
            // configuration change) the waiter is still blocked on the same
            // request id; after process death there is no waiter and the
            // result must not be delivered into an unrelated new request.
            String id = savedInstanceState.getString(KEY_REQUEST_ID);
            Request current = current();
            if (id != null && current != null && id.equals(current.id)) {
                mRequest = current;
            } else {
                android.util.Log.i("GpuiPermission", "Recreated after process death, waiting for result");
            }
            mWaitingForResult = true;
            return;
        }

        mRequest = current();
        if (mRequest != null && mRequest.permissions.length > 0) {
            mWaitingForResult = true;
            requestPermissions(mRequest.permissions, PERMISSION_REQUEST_CODE);
        } else {
            deliverResult(null);
            finish();
        }
    }

    @Override
    protected void onSaveInstanceState(Bundle outState) {
        super.onSaveInstanceState(outState);
        outState.putBoolean(KEY_WAITING, mWaitingForResult);
        if (mRequest != null) outState.putString(KEY_REQUEST_ID, mRequest.id);
    }

    @Override
    public void onRequestPermissionsResult(int requestCode, String[] permissions, int[] grantResults) {
        super.onRequestPermissionsResult(requestCode, permissions, grantResults);
        mWaitingForResult = false;
        if (requestCode == PERMISSION_REQUEST_CODE) {
            deliverResult(grantResults);
        }
        finish();
    }

    @Override
    public void onBackPressed() {
        mWaitingForResult = false;
        deliverResult(null);
        super.onBackPressed();
    }

    @Override
    protected void onDestroy() {
        // Finishing without a result callback (back press, task removed,
        // dialog closed by the system) must release the worker instead of
        // leaving it blocked until the timeout. A configuration-change
        // destroy keeps the waiter for the recreated instance.
        if (isFinishing()) {
            mWaitingForResult = false;
            deliverResult(null);
        }
        super.onDestroy();
    }

    private void deliverResult(int[] grantResults) {
        Request request = mRequest;
        if (request == null) {
            // Process death recovery — this instance owns no request.
            android.util.Log.i("GpuiPermission", "No request (process death recovery), finishing");
            return;
        }
        request.deliver(grantResults);
    }
}
