package dev.gpui.mobile;

import android.Manifest;
import android.app.Activity;
import android.content.ContentResolver;
import android.content.ContentUris;
import android.content.pm.PackageManager;
import android.database.Cursor;
import android.graphics.Bitmap;
import android.graphics.BitmapFactory;
import android.media.MediaMetadataRetriever;
import android.net.Uri;
import android.os.Build;
import android.provider.MediaStore;
import android.util.Log;
import android.util.Size;

import java.io.File;
import java.io.FileOutputStream;
import java.io.InputStream;
import java.util.ArrayList;
import java.util.Arrays;
import java.util.concurrent.atomic.AtomicInteger;

/**
 * Device media library bridge for the attachment bottom sheet.
 *
 * <p>Lists MediaStore collections (Media = images + videos, Music = audio,
 * Files = documents/other), checks and requests the runtime permissions those
 * collections need, writes cached JPEG thumbnails and imports selected content
 * URIs into the app cache the same way {@link GpuiPathPicker} does.</p>
 *
 * <p>Every method here blocks (ContentResolver, MediaStore, disk I/O, and for
 * {@link #requestTabPermissions} the runtime permission dialog). Rust calls
 * them from worker threads only — never from the GPUI render thread or the
 * Android main thread.</p>
 */
public final class GpuiMediaLibrary {
    private static final String TAG = "GpuiMediaLibrary";

    /** Tab ids shared with Rust ({@code MediaTab::index}). */
    private static final int TAB_MEDIA = 0;
    private static final int TAB_MUSIC = 1;
    private static final int TAB_FILES = 2;

    /** Longest side of a cached thumbnail, in pixels. */
    private static final int THUMB_SIDE = 256;
    private static final int THUMB_QUALITY = 85;
    private static final String THUMB_DIR = "media-thumbs";
    /** Files kept in the thumbnail cache directory before the oldest go. */
    private static final int THUMB_CACHE_LIMIT = 512;
    private static final AtomicInteger sThumbWrites = new AtomicInteger();

    /** Called by a Rust worker, never the UI or GPUI event thread. */
    public static String[] queryTab(Activity activity, int tab, int offset, int limit) {
        if (activity == null || offset < 0 || limit <= 0) return new String[0];
        ContentResolver resolver = activity.getContentResolver();
        Uri collection;
        String selection;
        boolean withDuration;
        switch (tab) {
            case TAB_MEDIA:
                collection = MediaStore.Files.getContentUri("external");
                selection = MediaStore.Files.FileColumns.MEDIA_TYPE + " IN ("
                        + MediaStore.Files.FileColumns.MEDIA_TYPE_IMAGE + ","
                        + MediaStore.Files.FileColumns.MEDIA_TYPE_VIDEO + ")";
                withDuration = true;
                break;
            case TAB_MUSIC:
                collection = MediaStore.Audio.Media.EXTERNAL_CONTENT_URI;
                selection = null;
                withDuration = true;
                break;
            default:
                collection = MediaStore.Files.getContentUri("external");
                // Non-media files: documents, archives, downloads. Playlists
                // (media_type 4) are excluded because they are not attachments
                // a user picks by hand.
                selection = MediaStore.Files.FileColumns.MEDIA_TYPE + " NOT IN ("
                        + MediaStore.Files.FileColumns.MEDIA_TYPE_IMAGE + ","
                        + MediaStore.Files.FileColumns.MEDIA_TYPE_AUDIO + ","
                        + MediaStore.Files.FileColumns.MEDIA_TYPE_VIDEO + ","
                        + MediaStore.Files.FileColumns.MEDIA_TYPE_PLAYLIST + ")";
                withDuration = false;
                break;
        }
        selection = withPending(selection);
        try {
            return queryRows(resolver, collection, projection(withDuration), selection, offset, limit);
        } catch (SecurityException denied) {
            // The permission can be revoked between the check and the query.
            // Report `null` (query failed), never an empty page: Rust would
            // read an empty array as "library is empty" and hide the
            // «Разрешить доступ» button.
            Log.w(TAG, "MediaStore access denied for tab " + tab, denied);
            return null;
        } catch (RuntimeException error) {
            if (!withDuration) {
                Log.w(TAG, "MediaStore query failed for tab " + tab, error);
                return null;
            }
        }
        // Some providers do not expose the duration column on the Files view;
        // retry without it so the list still loads.
        try {
            return queryRows(resolver, collection, projection(false), selection, offset, limit);
        } catch (SecurityException denied) {
            Log.w(TAG, "MediaStore access denied for tab " + tab, denied);
            return null;
        } catch (RuntimeException error) {
            Log.w(TAG, "MediaStore query failed for tab " + tab, error);
            return null;
        }
    }

    /** Whether the runtime permissions required for {@code tab} are granted. */
    public static boolean hasTabPermission(Activity activity, int tab) {
        if (activity == null) return false;
        for (String permission : permissionsForTab(tab)) {
            if (activity.checkSelfPermission(permission) != PackageManager.PERMISSION_GRANTED) {
                return false;
            }
        }
        return true;
    }

    /**
     * Shows the runtime permission dialog for {@code tab}. Blocking: the
     * caller waits on the transparent {@link GpuiPermissionActivity} until the
     * user answers or the system closes it. Returns whether every required
     * permission is granted afterwards.
     */
    public static boolean requestTabPermissions(Activity activity, int tab) {
        if (activity == null) return false;
        String[] permissions = permissionsForTab(tab);
        if (permissions.length == 0) return true;
        if (hasTabPermission(activity, tab)) return true;
        StringBuilder joined = new StringBuilder();
        for (String permission : permissions) {
            if (joined.length() > 0) joined.append('|');
            joined.append(permission);
        }
        try {
            GpuiPermissions.requestPermissions(activity, joined.toString());
        } catch (RuntimeException error) {
            Log.w(TAG, "permission request failed for tab " + tab, error);
            return false;
        }
        return hasTabPermission(activity, tab);
    }

    /** Opens the app's system settings page (fallback after a denial). */
    public static boolean openSettings(Activity activity) {
        if (activity == null) return false;
        try {
            return GpuiPermissions.openAppSettings(activity);
        } catch (RuntimeException error) {
            Log.w(TAG, "openSettings failed", error);
            return false;
        }
    }

    /**
     * Generates (or reuses) a JPEG thumbnail for {@code uriText} in
     * {@code getCacheDir()/media-thumbs/<key>.jpg} and returns its absolute
     * path, or {@code null} when no thumbnail can be produced (audio,
     * documents, undecodable media, revoked permission).
     */
    public static String thumbnail(Activity activity, String uriText, String key) {
        if (activity == null || uriText == null || key == null) return null;
        // `key` becomes part of a file name: accept hex only and never a path.
        if (key.isEmpty() || !key.matches("[0-9a-fA-F]+")) return null;
        try {
            File dir = new File(activity.getCacheDir(), THUMB_DIR);
            if (!dir.isDirectory() && !dir.mkdirs()) return null;
            File target = new File(dir, key + ".jpg");
            if (target.isFile() && target.length() > 0) {
                return target.getAbsolutePath();
            }
            Bitmap bitmap = loadBitmap(activity, Uri.parse(uriText));
            if (bitmap == null) return null;
            Bitmap scaled = scaleBitmap(bitmap);
            File temp = new File(dir, key + ".tmp");
            boolean written = false;
            try (FileOutputStream output = new FileOutputStream(temp)) {
                written = scaled.compress(Bitmap.CompressFormat.JPEG, THUMB_QUALITY, output);
            } finally {
                if (!scaled.isRecycled()) scaled.recycle();
            }
            if (!written || temp.length() == 0) {
                temp.delete();
                return null;
            }
            if (!temp.renameTo(target)) {
                temp.delete();
                // Another worker may have finished the same thumbnail first.
                if (!target.isFile() || target.length() == 0) return null;
            }
            pruneThumbs(dir);
            return target.getAbsolutePath();
        } catch (Exception error) {
            Log.w(TAG, "thumbnail failed: " + uriText, error);
            return null;
        }
    }

    /**
     * Copies a MediaStore content URI into {@code cache/gpui-import-<uuid>/}
     * (same layout and name sanitizing as {@link GpuiPathPicker}) and returns
     * the imported file's absolute path, or {@code null} on failure.
     */
    public static String importMedia(Activity activity, String uriText) {
        if (activity == null || uriText == null) return null;
        try {
            Uri uri = Uri.parse(uriText);
            File file = GpuiPathPicker.importUri(
                    activity.getContentResolver(), uri, activity.getCacheDir());
            return file.getAbsolutePath();
        } catch (Exception error) {
            Log.e(TAG, "import failed: " + uriText, error);
            return null;
        }
    }

    // ── Internals ──────────────────────────────────────────────────────────

    private static String[] permissionsForTab(int tab) {
        if (Build.VERSION.SDK_INT >= 33) {
            switch (tab) {
                case TAB_MEDIA:
                    return new String[] {
                        Manifest.permission.READ_MEDIA_IMAGES,
                        Manifest.permission.READ_MEDIA_VIDEO,
                    };
                case TAB_MUSIC:
                    return new String[] { Manifest.permission.READ_MEDIA_AUDIO };
                default:
                    // Android 13+ has no runtime permission for documents and
                    // other files. MediaStore exposes only what the app owns;
                    // the SAF "Browse…" picker covers every other document.
                    return new String[0];
            }
        }
        return new String[] { Manifest.permission.READ_EXTERNAL_STORAGE };
    }

    private static String withPending(String selection) {
        if (Build.VERSION.SDK_INT < 29) return selection;
        if (selection == null || selection.isEmpty()) return "is_pending = 0";
        return selection + " AND is_pending = 0";
    }

    private static String[] projection(boolean withDuration) {
        if (withDuration) {
            return new String[] {
                MediaStore.MediaColumns._ID,
                MediaStore.MediaColumns.DISPLAY_NAME,
                MediaStore.MediaColumns.SIZE,
                MediaStore.MediaColumns.MIME_TYPE,
                MediaStore.MediaColumns.DATE_ADDED,
                MediaStore.MediaColumns.DATE_MODIFIED,
                "duration",
            };
        }
        return new String[] {
            MediaStore.MediaColumns._ID,
            MediaStore.MediaColumns.DISPLAY_NAME,
            MediaStore.MediaColumns.SIZE,
            MediaStore.MediaColumns.MIME_TYPE,
            MediaStore.MediaColumns.DATE_ADDED,
            MediaStore.MediaColumns.DATE_MODIFIED,
        };
    }

    /**
     * Queries newest-first. MediaProvider is SQLite-backed, so LIMIT/OFFSET
     * appended to the sort order pages across API levels; if a provider
     * rejects that, the fallback fetches the sorted rows and skips the offset
     * by moving the cursor. `_ID DESC` is a tie-breaker: DATE_ADDED has
     * second resolution, and OFFSET paging over an unstable order of equal
     * rows can skip or duplicate entries.
     */
    private static Cursor query(ContentResolver resolver, Uri collection, String[] projection,
            String selection, int offset, int limit) {
        String sortOrder = MediaStore.MediaColumns.DATE_ADDED + " DESC, "
                + MediaStore.MediaColumns._ID + " DESC";
        try {
            Cursor cursor = resolver.query(collection, projection, selection, null,
                    sortOrder + " LIMIT " + limit + " OFFSET " + offset);
            if (cursor != null) return cursor;
        } catch (RuntimeException error) {
            Log.w(TAG, "paged MediaStore query rejected, falling back to cursor skip", error);
        }
        Cursor cursor = resolver.query(collection, projection, selection, null, sortOrder);
        if (cursor != null && offset > 0) {
            cursor.moveToPosition(offset - 1);
        }
        return cursor;
    }

    private static String[] queryRows(ContentResolver resolver, Uri collection,
            String[] projection, String selection, int offset, int limit) {
        Cursor cursor = query(resolver, collection, projection, selection, offset, limit);
        // A null cursor means the provider failed without throwing. Report
        // `null` (query failed) so Rust maps it to a permission re-check / error
        // instead of showing an empty "Ready" library. A non-null empty cursor
        // still produces an empty array (genuinely empty library).
        if (cursor == null) return null;
        ArrayList<String> rows = new ArrayList<>(Math.min(limit, 64));
        try {
            int idCol = cursor.getColumnIndex(MediaStore.MediaColumns._ID);
            int nameCol = cursor.getColumnIndex(MediaStore.MediaColumns.DISPLAY_NAME);
            int sizeCol = cursor.getColumnIndex(MediaStore.MediaColumns.SIZE);
            int mimeCol = cursor.getColumnIndex(MediaStore.MediaColumns.MIME_TYPE);
            int addedCol = cursor.getColumnIndex(MediaStore.MediaColumns.DATE_ADDED);
            int modifiedCol = cursor.getColumnIndex(MediaStore.MediaColumns.DATE_MODIFIED);
            int durationCol = cursor.getColumnIndex("duration");
            while (rows.size() < limit && cursor.moveToNext()) {
                long id = idCol >= 0 ? cursor.getLong(idCol) : -1L;
                if (id < 0) continue;
                String name = nameCol >= 0 && !cursor.isNull(nameCol)
                        ? cursor.getString(nameCol) : null;
                long size = sizeCol >= 0 && !cursor.isNull(sizeCol)
                        ? cursor.getLong(sizeCol) : 0L;
                String mime = mimeCol >= 0 && !cursor.isNull(mimeCol)
                        ? cursor.getString(mimeCol) : null;
                long duration = durationCol >= 0 && !cursor.isNull(durationCol)
                        ? cursor.getLong(durationCol) : -1L;
                long seconds = 0L;
                if (addedCol >= 0 && !cursor.isNull(addedCol)) {
                    seconds = cursor.getLong(addedCol);
                }
                if (seconds <= 0 && modifiedCol >= 0 && !cursor.isNull(modifiedCol)) {
                    seconds = cursor.getLong(modifiedCol);
                }
                long dateMs = seconds > 0 ? seconds * 1000L : 0L;
                Uri rowUri = ContentUris.withAppendedId(collection, id);
                // Row format shared with `parse_android_row` in Rust:
                // uri \t name \t size \t mime \t durationMs \t dateMs
                rows.add(rowUri.toString()
                        + "\t" + sanitize(name)
                        + "\t" + size
                        + "\t" + sanitize(mime)
                        + "\t" + duration
                        + "\t" + dateMs);
            }
        } finally {
            cursor.close();
        }
        return rows.toArray(new String[0]);
    }

    private static String sanitize(String value) {
        if (value == null) return "";
        return value.replace('\t', '_').replace('\n', '_').replace('\r', '_');
    }

    private static Bitmap loadBitmap(Activity activity, Uri uri) {
        ContentResolver resolver = activity.getContentResolver();
        if (Build.VERSION.SDK_INT >= 29) {
            try {
                return resolver.loadThumbnail(
                        uri, new Size(THUMB_SIDE * 2, THUMB_SIDE * 2), null);
            } catch (Exception ignored) {
                // Fall through to the manual decoders below.
            }
        }
        String mime = null;
        try {
            mime = resolver.getType(uri);
        } catch (Exception ignored) {
        }
        if (mime != null && mime.startsWith("video/")) {
            MediaMetadataRetriever retriever = new MediaMetadataRetriever();
            try {
                retriever.setDataSource(activity, uri);
                return retriever.getFrameAtTime(0, MediaMetadataRetriever.OPTION_CLOSEST_SYNC);
            } catch (Exception error) {
                Log.w(TAG, "video thumbnail failed: " + uri, error);
                return null;
            } finally {
                try {
                    retriever.release();
                } catch (Exception ignored) {
                }
            }
        }
        try {
            BitmapFactory.Options bounds = new BitmapFactory.Options();
            bounds.inJustDecodeBounds = true;
            try (InputStream input = resolver.openInputStream(uri)) {
                if (input == null) return null;
                BitmapFactory.decodeStream(input, null, bounds);
            }
            int sample = 1;
            int longest = Math.max(bounds.outWidth, bounds.outHeight);
            while (longest > 0 && longest / (sample * 2) >= THUMB_SIDE * 2) {
                sample *= 2;
            }
            BitmapFactory.Options options = new BitmapFactory.Options();
            options.inSampleSize = sample;
            try (InputStream input = resolver.openInputStream(uri)) {
                if (input == null) return null;
                return BitmapFactory.decodeStream(input, null, options);
            }
        } catch (Exception error) {
            Log.w(TAG, "image thumbnail failed: " + uri, error);
            return null;
        }
    }

    private static Bitmap scaleBitmap(Bitmap source) {
        int width = source.getWidth();
        int height = source.getHeight();
        int longest = Math.max(width, height);
        if (longest <= THUMB_SIDE) return source;
        float scale = THUMB_SIDE / (float) longest;
        int targetWidth = Math.max(1, Math.round(width * scale));
        int targetHeight = Math.max(1, Math.round(height * scale));
        Bitmap scaled = Bitmap.createScaledBitmap(source, targetWidth, targetHeight, true);
        if (scaled != source) source.recycle();
        return scaled;
    }

    private static void pruneThumbs(File dir) {
        // Listing the directory on every write would be wasteful; check every
        // 32nd thumbnail.
        if ((sThumbWrites.incrementAndGet() & 31) != 0) return;
        File[] files = dir.listFiles();
        if (files == null || files.length <= THUMB_CACHE_LIMIT) return;
        Arrays.sort(files, (left, right) -> Long.compare(left.lastModified(), right.lastModified()));
        int remove = files.length - THUMB_CACHE_LIMIT;
        for (int index = 0; index < remove; index++) {
            files[index].delete();
        }
    }

    private GpuiMediaLibrary() {}
}
