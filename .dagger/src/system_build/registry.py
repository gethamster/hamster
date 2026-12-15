"""Validate publication destinations and select their registry login protocol."""
import re


def username(destination, component=None):
    path = r"[a-z0-9][a-z0-9._/-]*"
    google = r"[a-z0-9-]+-docker\.pkg\.dev/[a-z][a-z0-9-]+/" + path
    amazon = r"[0-9]{12}\.dkr\.ecr\.[a-z]{2}(?:-[a-z]+)+-[0-9]+\.amazonaws\.com/" + path
    if not isinstance(destination, str) or any(part in ("", ".", "..") for part in destination.split("/")):
        raise ValueError("Invalid image publication destination")
    if component is not None and destination.rsplit("/", 1)[-1] != component:
        raise ValueError("Image destination must name the selected component")
    if re.fullmatch(amazon, destination):
        return "AWS"
    if re.fullmatch(google, destination):
        return "oauth2accesstoken"
    raise ValueError("Image destination must be an Artifact Registry or ECR repository")
