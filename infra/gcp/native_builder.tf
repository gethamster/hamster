# Optional native image publisher on the separate horde-build cluster. Its KSA
# has GAR write permission only; ordinary ARC runners retain no publisher grant.
variable "enable_native_adam_builder" {
  type    = bool
  default = false
}

resource "google_artifact_registry_repository_iam_member" "native_adam_builder" {
  count      = var.enable_native_adam_builder ? 1 : 0
  location   = google_artifact_registry_repository.system.location
  repository = google_artifact_registry_repository.system.repository_id
  role       = "roles/artifactregistry.writer"
  member     = "principal://iam.googleapis.com/projects/${data.google_project.system.number}/locations/global/workloadIdentityPools/${var.project_id}.svc.id.goog/subject/ns/adam-publisher/sa/adam-image-builder"
}
