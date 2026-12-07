# anacron-tui

A small TUI ([ratatui](https://ratatui.rs/)) to manage **per-user** [anacron](https://doc.ubuntu-fr.org/anacron) jobs: they run as you, with no `sudo`.

## Install

```bash
cargo run --release
```

1. In the TUI, press **`t` (install timer)**. This writes the systemd user timer and enables it.
   Running it again is safe: it rewrites the same unit files and re-enables the timer, which is already enabled, so nothing changes. The only exception is if you edited the unit files by hand: those edits are overwritten.
2. Allow your jobs to run when you are not logged in (needed once per machine):
   ```bash
   sudo loginctl enable-linger "$USER"
   loginctl show-user "$USER" -p Linger   # should print Linger=yes
   ```

Keys: `a` add, `e` edit, `d` delete, `r` run now, `o` edit script, `s` show script, `t` install timer, `v` view anacrontab, `q` quit.

### Scripts

Most jobs run a script. The script of a job is the first token in its command that is an existing file (`~`, `$HOME` and `${HOME}` are expanded).

- `o` opens it in `$VISUAL` / `$EDITOR` (default `vi`), then returns to the TUI.
- `s` shows its contents.
- The script of the selected job is shown at the bottom of the job table.
- File paths are clickable: they are emitted as [OSC 8 hyperlinks](https://gist.github.com/egmontkob/eb114294efbcd5adb1944c9f3cb5feda) to `file://…`. Ctrl+click (Cmd+click on macOS) them in terminals that support it, such as GNOME Terminal, Konsole, kitty, WezTerm, iTerm2 and Windows Terminal. Under tmux, add `set -ga terminal-features "*:hyperlinks"`. Clicking opens the file with your desktop's default application.

## Good to know

- Jobs are stored in `~/.anacron/anacrontab`, **not** in `/etc/anacrontab`. The system file is root's and is not touched.
- anacron runs jobs with a minimal `PATH` (`/usr/local/bin:/usr/bin:/bin`). Scripts that use Volta, pnpm or nvm must add those to `PATH` themselves (see `demo/ccusage-backup.sh`).
- `r` (run now) runs the command from the TUI with your shell environment, not anacron's. A job can therefore work with `r` and fail under anacron because of `PATH`. Use the forced run below to test the real conditions.

## Checking results

```bash
systemctl --user list-timers anacron-user.timer       # last / next trigger
journalctl --user -u anacron-user.service -n 50       # what anacron started or skipped
tail ~/.anacron/logs/<job-id>.log                     # job output (if the job redirects there)
head ~/.anacron/spool/*                               # last run date of each job (YYYYMMDD)
anacron -T -t ~/.anacron/anacrontab                   # check anacrontab syntax

# Force a run now, in anacron's environment, in the foreground (-d)
anacron -f -n -d -t ~/.anacron/anacrontab -S ~/.anacron/spool [job-id]
```

## Technical details

Files:

```
~/.anacron/anacrontab                           job table: period(days|@monthly|@yearly)  delay(min)  job-id  command
~/.anacron/spool/<job-id>                       last run date, written by anacron
~/.config/systemd/user/anacron-user.service     runs: anacron -d -s -t ~/.anacron/anacrontab -S ~/.anacron/spool
~/.config/systemd/user/anacron-user.timer       hourly + 5 min after boot, Persistent=true
```

The timer fires every hour. anacron then runs only the jobs whose period has elapsed since the date in their spool file, so a missed day (machine off) is caught up at the next trigger.

`t` is equivalent to writing the two unit files above, then running:

```bash
systemctl --user daemon-reload
systemctl --user enable --now anacron-user.timer
```

It does not enable lingering. Without lingering, systemd user timers only run while you have an open session.

## systemd timer vs crontab

The trigger only has to call anacron regularly. anacron decides which jobs are due. A crontab line works too:

```
@hourly /usr/sbin/anacron -s -t $HOME/.anacron/anacrontab -S $HOME/.anacron/spool
```

anacron-tui uses a systemd user timer because:

- anacron's output goes to the journal (`journalctl --user -u anacron-user.service`). With cron it is mailed through `MAILTO` or lost.
- The TUI can read the timer's status (`systemctl --user is-active`).
- `OnBootSec=5min` runs pending jobs shortly after boot, once the session (and Dropbox) is up.
- systemd is on almost every Linux desktop. cron is not always installed, and Ubuntu's system anacron is itself started by a systemd timer.

What crontab does better: it runs whether or not you are logged in, so it needs no lingering. It is also a single line, with no unit files.

## Demo scripts

- `demo/claude-backup.sh`: rsync of `~/.claude/projects` into `~/.claude-backups`, plus a dated zip in Dropbox.
- `demo/ccusage-backup.sh`: saves `pnpx ccusage monthly --json` as a dated file in `~/Dropbox/LBKE/opérations/claude/backups-ccusage`. The folder is re-created with `mkdir -p` on every run, and the output is validated as JSON before being copied.

Example job line, using a script copied to `~/.anacron/jobs/`:

```
1	10	ccusage-backup	$HOME/.anacron/jobs/ccusage-backup.sh >> $HOME/.anacron/logs/ccusage-backup.log 2>&1
```
