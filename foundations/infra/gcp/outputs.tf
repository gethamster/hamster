output "cluster_name" {
  value = google_container_cluster.system.name
}

output "kube_context" {
  value = "gke_${var.project_id}_${var.zone}_${google_container_cluster.system.name}"
}

output "registry" {
  value = "${var.region}-docker.pkg.dev/${var.project_id}/${google_artifact_registry_repository.system.repository_id}"
}

output "snapshot_bucket" {
  value = google_storage_bucket.snapshots.name
}

output "backup_bucket" {
  value = google_storage_bucket.backups.name
}

output "walgit_bucket" {
  value = google_storage_bucket.walgit.name
}

output "walgit_service_account" {
  value = google_service_account.walgit.email
}

output "releases_service_account" {
  value = google_service_account.releases.email
}

output "release_publisher_submitter" {
  value = google_service_account.release_submit.email
}

output "release_publisher_builder" {
  value = google_service_account.release_build.name
}

output "release_build_bucket" {
  value = google_storage_bucket.release_builds.name
}
