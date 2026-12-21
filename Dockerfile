# Wraps the statically linked binary built with Rattle (see README). No base image, no shell.
FROM scratch
COPY gatus-relay /gatus-relay
ENTRYPOINT ["/gatus-relay"]
