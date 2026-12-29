package org.andruna.answers;

import android.app.job.JobInfo;
import android.app.job.JobParameters;
import android.app.job.JobScheduler;
import android.app.job.JobService;
import android.content.ComponentName;
import android.content.Context;
import android.net.Uri;

/**
 * Waits for a change of the content of {@link FirstProvider} and schedules
 * itself again on every run, as JobInfo.Builder.addTriggerContentUri tells
 * an app that follows its content.
 */
public class TriggeredJob extends JobService {
    static final Uri ITEMS = Uri.parse("content://org.andruna.answers.first/items");
    static int runs;
    static String told = "nothing";

    static int schedule(Context context) {
        return context.getSystemService(JobScheduler.class).schedule(new JobInfo.Builder(5,
                new ComponentName(context, TriggeredJob.class))
                .addTriggerContentUri(new JobInfo.TriggerContentUri(ITEMS,
                        JobInfo.TriggerContentUri.FLAG_NOTIFY_FOR_DESCENDANTS))
                .setTriggerContentUpdateDelay(500)
                .build());
    }

    @Override
    public boolean onStartJob(JobParameters job) {
        runs++;
        if (job.getTriggeredContentUris() != null) {
            told = job.getTriggeredContentUris()[0] + " "
                    + job.getTriggeredContentAuthorities()[0];
        }
        schedule(this);
        return false;
    }

    @Override
    public boolean onStopJob(JobParameters job) {
        return false;
    }
}
