package org.andruna.answers;

import android.app.job.JobParameters;
import android.app.job.JobService;

/** The service of jobs that only wait. */
public class WaitingJob extends JobService {
    @Override
    public boolean onStartJob(JobParameters params) {
        return false;
    }

    @Override
    public boolean onStopJob(JobParameters params) {
        return false;
    }
}
