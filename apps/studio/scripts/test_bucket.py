#!/usr/bin/env python3
"""Create the versioned knowledge bucket for Studio's database tests.

Reads SYSTEM_KNOWLEDGE_S3_{ENDPOINT,BUCKET,REGION,ACCESS_KEY,SECRET_KEY}; for scratch
S3-compatible services (RustFS) only.
"""

import datetime
import hashlib
import hmac
import os
import urllib.error
import urllib.parse
import urllib.request

VERSIONING = (b'<VersioningConfiguration xmlns="http://s3.amazonaws.com/doc/2006-03-01/">'
              b"<Status>Enabled</Status></VersioningConfiguration>")


def request(env, method, path, body=b"", query=None):
    """Issue a SigV4 request without printing the credential."""
    now = datetime.datetime.now(datetime.timezone.utc)
    stamp, day = now.strftime("%Y%m%dT%H%M%SZ"), now.strftime("%Y%m%d")
    region = env["SYSTEM_KNOWLEDGE_S3_REGION"]
    endpoint = env["SYSTEM_KNOWLEDGE_S3_ENDPOINT"].rstrip("/")
    query_string = urllib.parse.urlencode(sorted((query or {}).items()))
    digest = hashlib.sha256(body).hexdigest()
    headers = {"host": urllib.parse.urlsplit(endpoint).netloc, "x-amz-content-sha256": digest,
               "x-amz-date": stamp}
    names = ";".join(sorted(headers))
    canonical = "\n".join([method, path, query_string,
                           "".join(f"{k}:{headers[k]}\n" for k in sorted(headers)), names, digest])
    scope = f"{day}/{region}/s3/aws4_request"
    signing = "\n".join(["AWS4-HMAC-SHA256", stamp, scope, hashlib.sha256(canonical.encode()).hexdigest()])
    key = ("AWS4" + env["SYSTEM_KNOWLEDGE_S3_SECRET_KEY"]).encode()
    for part in (day, region, "s3", "aws4_request"):
        key = hmac.new(key, part.encode(), hashlib.sha256).digest()
    signature = hmac.new(key, signing.encode(), hashlib.sha256).hexdigest()
    headers["Authorization"] = (f"AWS4-HMAC-SHA256 Credential={env['SYSTEM_KNOWLEDGE_S3_ACCESS_KEY']}/{scope}, "
                                f"SignedHeaders={names}, Signature={signature}")
    url = endpoint + path + ("?" + query_string if query_string else "")
    req = urllib.request.Request(url, data=body, headers=headers, method=method)
    # A loopback service must not be routed through a host proxy.
    with urllib.request.build_opener(urllib.request.ProxyHandler({})).open(req, timeout=30) as response:
        return response.read()


def main():
    bucket = "/" + os.environ["SYSTEM_KNOWLEDGE_S3_BUCKET"]
    try:
        request(os.environ, "PUT", bucket)
    except urllib.error.HTTPError as error:
        if error.code != 409:  # BucketAlreadyOwnedByYou
            raise
    request(os.environ, "PUT", bucket, VERSIONING, {"versioning": ""})
    state = request(os.environ, "GET", bucket, query={"versioning": ""})
    if b"<Status>Enabled</Status>" not in state:
        raise SystemExit(f"versioning is not enabled on {bucket}")
    print(f"test bucket {bucket} is versioned")


if __name__ == "__main__":
    main()
