# native-package contains the verified Linux AX package contents at its root.
FROM debian:bookworm-slim@sha256:3783cc01769c7b2b1b83a5c5ad96c815348e28ed7da68e2e3687004faa906251
RUN apt-get update \
    && apt-get install -y --no-install-recommends python3 ca-certificates libssl3 \
    && rm -rf /var/lib/apt/lists/* \
    && useradd --uid 10001 --user-group --no-create-home system-native
COPY --from=native-package / /opt/system-native/
USER 10001:10001
EXPOSE 8080
ENTRYPOINT ["python3", "/opt/system-native/bin/native_package.py", "launch", "--package", "/opt/system-native", "--", "--host", "0.0.0.0", "--port", "8080"]
