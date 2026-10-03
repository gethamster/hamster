variable "project_id" {
  description = "Dedicated GCP project for a new system installation."
  type        = string
}

variable "region" {
  type    = string
  default = "us-central1"
}

variable "zone" {
  type    = string
  default = "us-central1-a"
}

variable "cluster_name" {
  type    = string
  default = "hamster-system"
}

variable "system_namespace" {
  type    = string
  default = "hamster-system"
}

variable "ate_namespace" {
  description = "Namespace of the Substrate atelet that pulls sandbox images."
  type        = string
  default     = "ate-system"
}

variable "atelet_service_account" {
  description = "Kubernetes ServiceAccount used by the Substrate atelet."
  type        = string
  default     = "atelet"
}

variable "admin_cidr" {
  description = "Operator subnet that can reach the private Kubernetes API over VPN or private routing."
  type        = string
}

variable "ax_node_count" {
  type    = number
  default = 3
  validation {
    condition     = var.ax_node_count >= 3
    error_message = "AX needs at least three initial worker nodes."
  }
}

variable "ax_machine_type" {
  type    = string
  default = "n2-standard-16"
}

variable "substrate_version_label" {
  description = "The exact atelet build label used by the pinned AX/Substrate installer."
  type        = string
  default     = "67253354"
}
