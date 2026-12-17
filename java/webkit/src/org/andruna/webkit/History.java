/*
 * A WebView's back/forward list for copyBackForwardList (ADR 0116).
 */
package org.andruna.webkit;

import android.graphics.Bitmap;
import android.webkit.WebBackForwardList;
import android.webkit.WebHistoryItem;

import org.json.JSONArray;
import org.json.JSONObject;

import java.util.ArrayList;
import java.util.Collections;
import java.util.List;

/**
 * The pages of one WebView's session history and which one is shown.
 * WebView2 has no API for the list: the host sends its entries from
 * DevTools ({@code historyList}) after each history change. Until that
 * answer comes (and if it never does), the list follows the host's
 * {@code history} events: the page shown, and whether there are pages
 * behind and ahead of it. As on Android the list is empty before the
 * first page is committed (index -1), and a copy never changes.
 */
final class History {
    private final List<Item> mEntries = new ArrayList<>();
    private int mIndex = -1;
    private int mNextId = 1;

    /**
     * A history change: the view shows {@code url}, with ({@code back})
     * or without pages behind it and ({@code forward}) ahead of it.
     */
    synchronized void changed(String url, boolean back, boolean forward) {
        if (url == null) return;
        Item current = current();
        if (current == null || !url.equals(current.mUrl)) {
            if (forward && mIndex > 0 && url.equals(mEntries.get(mIndex - 1).mUrl)) {
                mIndex--;
            } else if (back && mIndex + 1 < mEntries.size()
                    && url.equals(mEntries.get(mIndex + 1).mUrl)) {
                mIndex++;
            } else {
                // A new page: the pages ahead are gone.
                truncateAfterCurrent();
                mEntries.add(new Item(mNextId++, url, url, null));
                mIndex = mEntries.size() - 1;
            }
        }
        if (!forward) truncateAfterCurrent();
        if (!back && mIndex > 0) {
            mEntries.subList(0, mIndex).clear();
            mIndex = 0;
        }
    }

    private void truncateAfterCurrent() {
        if (mIndex + 1 < mEntries.size()) {
            mEntries.subList(mIndex + 1, mEntries.size()).clear();
        }
    }

    /**
     * The host's list ({@code historyList}: {@code index} and
     * {@code entries} of {@code url} and {@code title}). An entry at the
     * same place with the same URL keeps its id.
     */
    synchronized void list(JSONObject e) {
        JSONArray a = e.optJSONArray("entries");
        int index = e.optInt("index", -1);
        if (a == null || index < 0 || index >= a.length()) return;
        List<Item> next = new ArrayList<>(a.length());
        for (int i = 0; i < a.length(); i++) {
            JSONObject o = a.optJSONObject(i);
            String url = o == null ? "" : o.optString("url", "");
            String title = o == null ? "" : o.optString("title", "");
            Item before = i < mEntries.size() ? mEntries.get(i) : null;
            int id = before != null && before.mUrl.equals(url) ? before.mId : mNextId++;
            next.add(new Item(id, url, url, title.isEmpty() ? null : title));
        }
        mEntries.clear();
        mEntries.addAll(next);
        mIndex = index;
    }

    /** The shown page's title changed. */
    synchronized void title(String title) {
        Item c = current();
        if (c == null) return;
        mEntries.set(mIndex, new Item(c.mId, c.mUrl, c.mOriginalUrl, title));
    }

    private Item current() {
        return mIndex >= 0 && mIndex < mEntries.size() ? mEntries.get(mIndex) : null;
    }

    /** A copy for the app; later changes do not reach it. */
    synchronized WebBackForwardList copy() {
        return new Copy(new ArrayList<>(mEntries), mIndex);
    }

    /** One page of the list; immutable. */
    static final class Item extends WebHistoryItem {
        final int mId;
        final String mUrl;
        final String mOriginalUrl;
        final String mTitle;

        Item(int id, String url, String originalUrl, String title) {
            mId = id;
            mUrl = url;
            mOriginalUrl = originalUrl;
            mTitle = title;
        }

        @Override
        @SuppressWarnings("deprecation")
        public int getId() {
            return mId;
        }

        @Override
        public String getUrl() {
            return mUrl;
        }

        @Override
        public String getOriginalUrl() {
            return mOriginalUrl;
        }

        @Override
        public String getTitle() {
            return mTitle;
        }

        @Override
        public Bitmap getFavicon() {
            // WebView2 gives favicons only for the page shown, as images
            // fetched on request; none is kept here.
            return null;
        }

        @Override
        protected Item clone() {
            return new Item(mId, mUrl, mOriginalUrl, mTitle);
        }
    }

    /** What copyBackForwardList returns. */
    static final class Copy extends WebBackForwardList {
        private static final long serialVersionUID = 1L;

        private final List<Item> mItems;
        private final int mCurrent;

        Copy(List<Item> items, int current) {
            mItems = Collections.unmodifiableList(items);
            mCurrent = current;
        }

        @Override
        public WebHistoryItem getCurrentItem() {
            return getItemAtIndex(mCurrent);
        }

        @Override
        public int getCurrentIndex() {
            return mCurrent;
        }

        @Override
        public WebHistoryItem getItemAtIndex(int index) {
            return index >= 0 && index < mItems.size() ? mItems.get(index) : null;
        }

        @Override
        public int getSize() {
            return mItems.size();
        }

        @Override
        protected Copy clone() {
            return new Copy(new ArrayList<>(mItems), mCurrent);
        }
    }
}
