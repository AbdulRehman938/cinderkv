# For bench/run.sh only: puts our release build into the same kind of container
# as Redis and Valkey. Phase 7 makes a proper image for users.
#
# bench/run.sh builds it with target/release as the folder to copy from.
FROM ubuntu:26.04
COPY kv-server /usr/local/bin/kv-server
# In this form no shell sits in between: the server is process 1 and receives
# the signal from "docker stop" itself.
ENTRYPOINT ["/usr/local/bin/kv-server"]
