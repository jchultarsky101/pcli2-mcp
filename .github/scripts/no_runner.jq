# Given a run's jobs, true only when at least one job was cancelled without ever
# getting a machine and no other job failed. A job that reached a machine has a
# runner name, so a real failure or a manual cancellation of running work is false.
[.jobs[] | select(.conclusion != "success" and .conclusion != "skipped")]
| length > 0 and all(.conclusion == "cancelled" and (.runner_name // "") == "")
