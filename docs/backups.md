# Backups and recovery

This is an optional operator procedure. Storage recovery and high availability
are not installation or release gates for this system.

The product controllers each keep their own SQLite database on a retained GKE
PersistentVolumeClaim. A CSI VolumeSnapshot of the whole disk is crash
consistent; SQLite will replay its WAL on restore. This is a recovery point,
not an application-level transaction across products. AX Redis, Substrate
PostgreSQL, GCS actor snapshots, ClickHouse, and WALGIT have separate storage.
These snapshots do not cover them.

Bundled WALGIT's PVC is a disposable bounded cache; back up and restore its
versioned GCS object bucket instead. The system VolumeSnapshot command does
not include that cache.

On a new cluster, install the retained GKE Persistent Disk snapshot class once:

```bash
kubectl --context "${GKE_CONTEXT}" apply -f foundations/infra/gcp/volume-snapshot-class.yaml
```

Check the class points to `pd.csi.storage.gke.io` with `Retain`. Then render
the snapshot request without writing:

```bash
system cluster snapshot --stack /secure/stack.json
```

After reviewing the six PVC names, including `data-adam-0`,
`runs-data-adam-0`, and `repos-horde-0`, and the exact context, create and wait for the
snapshots:

```bash
system cluster snapshot --stack /secure/stack.json \
  --apply --confirm-context "${GKE_CONTEXT}"
```

If an operator chooses to use these snapshots, store the manifest and the
corresponding `images.lock.json` together. Retained snapshots have storage cost
and do not expire automatically. To restore, create a **separate** test namespace and PVCs using each
`VolumeSnapshot` as `dataSource`, start the same pinned product images against
them, and run product recovery checks. Do not bind two live SQLite writers to
one PVC. A full recovery must also reconcile external Git branch heads,
in-flight Horde reservations, and release deployment records before reopening
public traffic.

The GCS backup bucket provisioned by OpenTofu is for future exported records and
off-cluster recovery material. This version does not export CSI snapshots to
that bucket or automate a full restore. Do not claim a recovery objective
without testing both the snapshot and GCS paths.
