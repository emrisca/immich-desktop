import { useCallback, useEffect, useState } from "react";
import {
  backUpNow,
  fetchBackups,
  inTauri,
  openBackupFolder,
  type Backups as BackupList,
} from "@/app/runtime";
import { Button } from "@/ui/Button";
import { Panel } from "@/ui/Panel";

const messageOf = (cause: unknown) => (cause instanceof Error ? cause.message : String(cause));
const size = (bytes: number) =>
  bytes < 1024 ** 2 ? `${Math.ceil(bytes / 1024)} KB` : `${(bytes / 1024 ** 2).toFixed(1)} MB`;

type Props = { onOpenLibrary: () => void };

export function Backups({ onOpenLibrary }: Props) {
  const [list, setList] = useState<BackupList | null>(null);
  const [error, setError] = useState<string | null>(null);
  const [asked, setAsked] = useState(false);

  const refresh = useCallback(async () => {
    try {
      setList(await fetchBackups());
    } catch (cause) {
      setError(messageOf(cause));
    }
  }, []);

  // A backup finishes on its own, so the list is simply re-read.
  useEffect(() => {
    if (!inTauri) {
      return;
    }
    void refresh();
    const timer = window.setInterval(() => void refresh(), 3000);
    return () => window.clearInterval(timer);
  }, [refresh]);

  const run = async (action: () => Promise<void>) => {
    setError(null);
    try {
      await action();
    } catch (cause) {
      setAsked(false);
      setError(messageOf(cause));
    }
  };

  const items = list?.items ?? [];

  return (
    <div className="page">
      <header>
        <p className="eyebrow">Backups</p>
        <h1 className="display display--sm">A copy you can restore</h1>
        <p className="lede">
          A backup holds the database: albums, people, dates and edits. It does not copy your
          photos, so keep a second copy of the library folder somewhere else.
        </p>
      </header>

      <Panel>
        <div className="section-head">
          <p className="eyebrow">Database backups</p>
          <span className="section-head__note">made daily while the app runs</span>
        </div>
        {items.length === 0 ? (
          <div className="empty">
            <span className="empty__title">No backups yet</span>
            <span className="empty__note">The first is made once the server has an account.</span>
          </div>
        ) : (
          <div className="services">
            {items.slice(0, 14).map((item) => (
              <div className="service" key={item.name}>
                <span className="service__dot service__dot--running" aria-hidden="true" />
                <div className="service__name">{new Date(item.made * 1000).toLocaleString()}</div>
                <div className="service__detail">{item.name}</div>
                <div className="service__port">{size(item.bytes)}</div>
              </div>
            ))}
          </div>
        )}
        <div className="phone__actions">
          <Button
            variant="primary"
            onClick={() => {
              setAsked(true);
              void run(backUpNow);
            }}
          >
            Back up now
          </Button>
          <Button onClick={() => void run(openBackupFolder)}>Open backup folder</Button>
          <Button variant="quiet" onClick={onOpenLibrary}>
            Restore in Immich
          </Button>
        </div>
        <p className="hint">
          {asked ? "Backup started. It appears above when it finishes. " : ""}
          To restore, open Immich and go to Administration, then Maintenance.
        </p>
        {error ? <p className="hint hint--flag">{error}</p> : null}
      </Panel>
    </div>
  );
}
