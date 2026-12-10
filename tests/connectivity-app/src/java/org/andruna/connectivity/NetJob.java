package org.andruna.connectivity;

import android.app.job.JobParameters;
import android.app.job.JobService;

/** A job that needs an unmetered network and runs until it is stopped. */
public class NetJob extends JobService {
    @Override
    public boolean onStartJob(JobParameters p) {
        MainActivity.report("job", "start " + p.getNetwork());
        return true;
    }

    @Override
    public void onNetworkChanged(JobParameters p) {
        MainActivity.report("job", "network " + p.getNetwork());
    }

    @Override
    public boolean onStopJob(JobParameters p) {
        MainActivity.report("job", "stop " + p.getStopReason());
        return true;
    }
}
