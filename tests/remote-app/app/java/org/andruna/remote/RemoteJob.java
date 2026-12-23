package org.andruna.remote;

import android.app.job.JobParameters;
import android.app.job.JobService;

/** A job in {@code :remote}. */
public class RemoteJob extends JobService {
    @Override
    public boolean onStartJob(JobParameters p) {
        App.report("job " + p.getJobId());
        return false;
    }

    @Override
    public boolean onStopJob(JobParameters p) {
        return false;
    }
}
