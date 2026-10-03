locals {
  services = toset([
    "artifactregistry.googleapis.com",
    "cloudbuild.googleapis.com",
    "compute.googleapis.com",
    "container.googleapis.com",
    "iam.googleapis.com",
    "run.googleapis.com",
    "storage.googleapis.com",
  ])
  bucket_suffix = replace(var.project_id, "_", "-")
}

data "google_project" "system" {
  project_id = var.project_id
}

resource "google_project_service" "required" {
  for_each           = local.services
  project            = var.project_id
  service            = each.value
  disable_on_destroy = false
}

resource "google_compute_network" "system" {
  name                    = "${var.cluster_name}-vpc"
  auto_create_subnetworks = false
  depends_on              = [google_project_service.required]
}

resource "google_compute_subnetwork" "system" {
  name          = "${var.cluster_name}-nodes"
  ip_cidr_range = "10.92.0.0/20"
  region        = var.region
  network       = google_compute_network.system.id
  secondary_ip_range {
    range_name    = "pods"
    ip_cidr_range = "10.96.0.0/14"
  }
  secondary_ip_range {
    range_name    = "services"
    ip_cidr_range = "10.100.0.0/20"
  }
  private_ip_google_access = true
}

resource "google_compute_router" "system" {
  name    = "${var.cluster_name}-router"
  region  = var.region
  network = google_compute_network.system.id
}

resource "google_compute_router_nat" "system" {
  name                               = "${var.cluster_name}-nat"
  router                             = google_compute_router.system.name
  region                             = var.region
  nat_ip_allocate_option             = "AUTO_ONLY"
  source_subnetwork_ip_ranges_to_nat = "ALL_SUBNETWORKS_ALL_IP_RANGES"
}

resource "google_service_account" "nodes" {
  account_id   = "hamster-system-nodes"
  display_name = "System GKE nodes"
  depends_on   = [google_project_service.required]
}

resource "google_project_iam_member" "node_logging" {
  project = var.project_id
  role    = "roles/logging.logWriter"
  member  = "serviceAccount:${google_service_account.nodes.email}"
}

resource "google_project_iam_member" "node_monitoring" {
  project = var.project_id
  role    = "roles/monitoring.metricWriter"
  member  = "serviceAccount:${google_service_account.nodes.email}"
}

resource "google_artifact_registry_repository" "system" {
  repository_id = "hamster-system"
  location      = var.region
  format        = "DOCKER"
  description   = "Digest-pinned system and AX images"
  docker_config {
    immutable_tags = true
  }
  depends_on = [google_project_service.required]
}

resource "google_artifact_registry_repository_iam_member" "node_pull" {
  location   = google_artifact_registry_repository.system.location
  repository = google_artifact_registry_repository.system.repository_id
  role       = "roles/artifactregistry.reader"
  member     = "serviceAccount:${google_service_account.nodes.email}"
}

resource "google_artifact_registry_repository_iam_member" "atelet_pull" {
  location   = google_artifact_registry_repository.system.location
  repository = google_artifact_registry_repository.system.repository_id
  role       = "roles/artifactregistry.reader"
  member     = "principal://iam.googleapis.com/projects/${data.google_project.system.number}/locations/global/workloadIdentityPools/${var.project_id}.svc.id.goog/subject/ns/${var.ate_namespace}/sa/${var.atelet_service_account}"
}

resource "google_service_account" "release_submit" {
  account_id   = "hamster-release-submit"
  display_name = "Releases image publication submitter"
  depends_on   = [google_project_service.required]
}

resource "google_service_account" "release_build" {
  account_id   = "hamster-release-build"
  display_name = "Releases image publication builder"
  depends_on   = [google_project_service.required]
}

resource "google_project_iam_member" "release_submit_builds" {
  project = var.project_id
  role    = "roles/cloudbuild.builds.editor"
  member  = "serviceAccount:${google_service_account.release_submit.email}"
}

resource "google_project_iam_member" "release_submit_service_usage" {
  project = var.project_id
  role    = "roles/serviceusage.serviceUsageConsumer"
  member  = "serviceAccount:${google_service_account.release_submit.email}"
}

resource "google_project_iam_member" "release_build_logging" {
  project = var.project_id
  role    = "roles/logging.logWriter"
  member  = "serviceAccount:${google_service_account.release_build.email}"
}

resource "google_service_account_iam_member" "release_submit_act_as_builder" {
  service_account_id = google_service_account.release_build.name
  role               = "roles/iam.serviceAccountUser"
  member             = "serviceAccount:${google_service_account.release_submit.email}"
}

resource "google_artifact_registry_repository_iam_member" "release_submit_registry" {
  location   = google_artifact_registry_repository.system.location
  repository = google_artifact_registry_repository.system.repository_id
  role       = "roles/artifactregistry.writer"
  member     = "serviceAccount:${google_service_account.release_submit.email}"
}

resource "google_artifact_registry_repository_iam_member" "release_build_registry" {
  location   = google_artifact_registry_repository.system.location
  repository = google_artifact_registry_repository.system.repository_id
  role       = "roles/artifactregistry.writer"
  member     = "serviceAccount:${google_service_account.release_build.email}"
}

resource "google_storage_bucket" "release_builds" {
  name                        = "${local.bucket_suffix}-system-releases-builds"
  location                    = var.region
  uniform_bucket_level_access = true
  public_access_prevention    = "enforced"
  force_destroy               = false
  depends_on                  = [google_project_service.required]
}

resource "google_storage_bucket_iam_member" "release_submit_objects" {
  bucket = google_storage_bucket.release_builds.name
  role   = "roles/storage.objectAdmin"
  member = "serviceAccount:${google_service_account.release_submit.email}"
}

resource "google_storage_bucket_iam_member" "release_submit_bucket" {
  bucket = google_storage_bucket.release_builds.name
  role   = "roles/storage.bucketViewer"
  member = "serviceAccount:${google_service_account.release_submit.email}"
}

resource "google_storage_bucket_iam_member" "release_build_objects" {
  bucket = google_storage_bucket.release_builds.name
  role   = "roles/storage.objectAdmin"
  member = "serviceAccount:${google_service_account.release_build.email}"
}

resource "google_storage_bucket_iam_member" "release_build_bucket" {
  bucket = google_storage_bucket.release_builds.name
  role   = "roles/storage.bucketViewer"
  member = "serviceAccount:${google_service_account.release_build.email}"
}

resource "google_storage_bucket" "snapshots" {
  name                        = "${local.bucket_suffix}-system-ax-snapshots"
  location                    = var.region
  uniform_bucket_level_access = true
  public_access_prevention    = "enforced"
  force_destroy               = false
  versioning { enabled = true }
  lifecycle { prevent_destroy = true }
  depends_on = [google_project_service.required]
}

resource "google_storage_bucket" "backups" {
  name                        = "${local.bucket_suffix}-system-backups"
  location                    = var.region
  uniform_bucket_level_access = true
  public_access_prevention    = "enforced"
  force_destroy               = false
  versioning { enabled = true }
  lifecycle { prevent_destroy = true }
  depends_on = [google_project_service.required]
}

resource "google_storage_bucket" "walgit" {
  name                        = "${local.bucket_suffix}-system-walgit"
  location                    = var.region
  uniform_bucket_level_access = true
  public_access_prevention    = "enforced"
  force_destroy               = false
  versioning { enabled = true }
  lifecycle { prevent_destroy = true }
  depends_on = [google_project_service.required]
}

resource "google_service_account" "walgit" {
  account_id   = "hamster-system-walgit"
  display_name = "WALGIT object store access"
  depends_on   = [google_project_service.required]
}

resource "google_service_account" "releases" {
  account_id   = "hamster-system-releases"
  display_name = "Releases GKE workload identity"
  depends_on   = [google_project_service.required]
}

resource "google_service_account_iam_member" "releases_workload_identity" {
  service_account_id = google_service_account.releases.name
  role               = "roles/iam.workloadIdentityUser"
  member             = "serviceAccount:${var.project_id}.svc.id.goog[${var.system_namespace}/releases]"
}

resource "google_service_account_iam_member" "walgit_workload_identity" {
  service_account_id = google_service_account.walgit.name
  role               = "roles/iam.workloadIdentityUser"
  member             = "serviceAccount:${var.project_id}.svc.id.goog[${var.system_namespace}/walgit]"
}

resource "google_storage_bucket_iam_member" "walgit_objects" {
  bucket = google_storage_bucket.walgit.name
  role   = "roles/storage.objectAdmin"
  member = "serviceAccount:${google_service_account.walgit.email}"
}

resource "google_storage_bucket_iam_member" "walgit_bucket" {
  bucket = google_storage_bucket.walgit.name
  role   = "roles/storage.bucketViewer"
  member = "serviceAccount:${google_service_account.walgit.email}"
}

resource "google_container_cluster" "system" {
  name                     = var.cluster_name
  location                 = var.zone
  network                  = google_compute_network.system.id
  subnetwork               = google_compute_subnetwork.system.id
  remove_default_node_pool = true
  initial_node_count       = 1
  deletion_protection      = true
  networking_mode          = "VPC_NATIVE"
  enable_shielded_nodes    = true

  private_cluster_config {
    enable_private_nodes    = true
    enable_private_endpoint = true
    master_ipv4_cidr_block  = "172.22.0.0/28"
  }
  master_authorized_networks_config {
    cidr_blocks {
      cidr_block   = var.admin_cidr
      display_name = "private-operator-network"
    }
  }
  ip_allocation_policy {
    cluster_secondary_range_name  = "pods"
    services_secondary_range_name = "services"
  }
  network_policy {
    enabled  = true
    provider = "CALICO"
  }
  addons_config {
    network_policy_config { disabled = false }
  }
  workload_identity_config {
    workload_pool = "${var.project_id}.svc.id.goog"
  }
  release_channel { channel = "REGULAR" }
  depends_on = [google_project_service.required]
}

resource "google_container_node_pool" "system" {
  name       = "system"
  cluster    = google_container_cluster.system.id
  location   = var.zone
  node_count = 2
  node_config {
    machine_type    = "e2-standard-8"
    service_account = google_service_account.nodes.email
    oauth_scopes    = ["https://www.googleapis.com/auth/cloud-platform"]
    workload_metadata_config { mode = "GKE_METADATA" }
  }
  management {
    auto_repair  = true
    auto_upgrade = true
  }
  depends_on = [google_artifact_registry_repository_iam_member.node_pull]
}

resource "google_container_node_pool" "ax_workers" {
  name       = "ax-workers"
  cluster    = google_container_cluster.system.id
  location   = var.zone
  node_count = var.ax_node_count
  node_config {
    machine_type    = var.ax_machine_type
    service_account = google_service_account.nodes.email
    oauth_scopes    = ["https://www.googleapis.com/auth/cloud-platform"]
    labels = {
      "ate.dev/substrate-version" = var.substrate_version_label
    }
    workload_metadata_config { mode = "GKE_METADATA" }
  }
  management {
    auto_repair  = true
    auto_upgrade = false
  }
  depends_on = [google_artifact_registry_repository_iam_member.node_pull]
}
