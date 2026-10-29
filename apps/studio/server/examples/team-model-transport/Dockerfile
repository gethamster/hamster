FROM nvcr.io/nvidia/base/ubuntu@sha256:d9461f428eea54e553add3a5158a0f245c6e1ea73efc59fff8e98e3d4a38e378
RUN apt-get update && apt-get install -y --no-install-recommends python3 ca-certificates && rm -rf /var/lib/apt/lists/*
COPY relay.py /usr/local/lib/team-model-transport.py
WORKDIR /sandbox
CMD ["/bin/sleep", "infinity"]
