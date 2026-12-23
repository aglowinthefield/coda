-- Each failed attempt of `mb_derive` queued another daily run, so the
-- MusicBrainz outage from 2026-12-17 left over 11,000 pending rebuilds of
-- about 73 s each (#141). Keep the one due first; the job queues its own
-- successor.
DELETE FROM job
 WHERE kind = 'mb_derive' AND status = 'pending'
   AND id <> (SELECT id FROM job
               WHERE kind = 'mb_derive' AND status = 'pending'
               ORDER BY run_after, id
               LIMIT 1);
