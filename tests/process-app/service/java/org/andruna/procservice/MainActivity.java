package org.andruna.procservice;

import android.app.Activity;
import android.os.Bundle;
import android.os.Process;
import android.widget.TextView;

/** Shows and reports the service's count. */
public class MainActivity extends Activity {
    @Override
    protected void onCreate(Bundle state) {
        super.onCreate(state);
        TextView t = new TextView(this);
        t.setText("Count " + CounterService.sCount);
        t.setTextSize(48);
        setContentView(t);
        CounterService.report("activity in " + Process.myPid() + " sees "
                + CounterService.sCount);
    }
}
