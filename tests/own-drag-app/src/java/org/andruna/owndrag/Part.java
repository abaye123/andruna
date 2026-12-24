package org.andruna.owndrag;

import android.app.Activity;
import android.content.ClipData;
import android.content.ClipDescription;
import android.graphics.Canvas;
import android.graphics.Point;
import android.util.Log;
import android.view.DragEvent;
import android.view.MotionEvent;
import android.view.View;

/** A part of a window that says what it hears of touches and drags. */
final class Part extends View implements View.OnDragListener {
    /** The columns a part to drag from has. */
    private static final int WHICH = 5;

    interface Drags {
        void drag(Part from, int which);
    }

    /** A picture of one color, held in its middle. */
    static final class Shadow extends View.DragShadowBuilder {
        static final int WIDTH = 80;
        static final int HEIGHT = 60;
        private final int mColor;

        Shadow(int color) {
            mColor = color;
        }

        @Override
        public void onProvideShadowMetrics(Point size, Point touch) {
            size.set(WIDTH, HEIGHT);
            touch.set(WIDTH / 2, HEIGHT / 2);
        }

        @Override
        public void onDrawShadow(Canvas canvas) {
            canvas.drawColor(mColor);
        }
    }

    private final Activity mActivity;
    private final String mName;
    private final boolean mTakes;
    private final Drags mDrags;
    private float mDownX;
    private boolean mMoved;

    /** With {@code drags}, a long press on it drags. */
    Part(Activity a, String name, int color, boolean takes, Drags drags) {
        super(a);
        mActivity = a;
        mName = name;
        mTakes = takes;
        mDrags = drags;
        setBackgroundColor(color);
        setOnDragListener(this);
        if (drags != null) {
            setOnLongClickListener(v -> {
                drags.drag(this, (int) (mDownX * WHICH / getWidth()));
                return true;
            });
        }
    }

    void say(String what) {
        Log.w("OwnDrag", "own-drag: " + mName + " " + what);
    }

    void sayPlace(int left, int top) {
        int[] at = new int[2];
        getLocationOnScreen(at);
        say("place " + (at[0] - left) + " " + (at[1] - top) + " " + getWidth() + " "
                + getHeight());
    }

    boolean start(ClipData data, int flags, int color) {
        return startDragAndDrop(data, new Shadow(color), "mine", flags);
    }

    @Override
    public boolean onTouchEvent(MotionEvent e) {
        switch (e.getActionMasked()) {
            case MotionEvent.ACTION_DOWN:
                mDownX = e.getX();
                say("down");
                break;
            case MotionEvent.ACTION_UP:
                say("up");
                break;
            case MotionEvent.ACTION_CANCEL:
                say("cancel");
                break;
            default:
                break;
        }
        return super.onTouchEvent(e) || mDrags != null;
    }

    private static String at(DragEvent e) {
        return (int) e.getX() + " " + (int) e.getY();
    }

    private static String type(ClipDescription d) {
        return d == null || d.getMimeTypeCount() == 0 ? "none" : d.getMimeType(0);
    }

    @Override
    public boolean onDrag(View v, DragEvent e) {
        switch (e.getAction()) {
            case DragEvent.ACTION_DRAG_STARTED:
                mMoved = false;
                say("started " + type(e.getClipDescription()) + " local=" + e.getLocalState());
                return mTakes || mDrags != null;
            case DragEvent.ACTION_DRAG_ENTERED:
                say("entered");
                return true;
            case DragEvent.ACTION_DRAG_LOCATION:
                if (!mMoved) {
                    mMoved = true;
                    say("over");
                }
                return true;
            case DragEvent.ACTION_DRAG_EXITED:
                say("exited");
                return true;
            case DragEvent.ACTION_DROP:
                ClipData d = e.getClipData();
                String text = d == null ? "nothing" : d.getItemAt(0).getText().toString();
                say("drop at " + at(e));
                say("dropped " + text + " local=" + e.getLocalState() + " permissions="
                        + (mActivity.requestDragAndDropPermissions(e) != null));
                return mTakes;
            case DragEvent.ACTION_DRAG_ENDED:
                say("ended " + e.getResult() + " " + at(e));
                return true;
            default:
                return true;
        }
    }
}
