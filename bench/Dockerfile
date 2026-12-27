# For bench/run.sh only: puts our release build into the same kind of container
# as Redis and Valkey. The image for users is made by the Dockerfile in the main
# folder. It has no shell, which bench/run.sh needs to read the memory use.
#
# bench/run.sh builds it with target/release as the folder to copy from.
FROM ubuntu:26.04
COPY cinderkv /usr/local/bin/cinderkv
# In this form no shell sits in between: the server is process 1 and receives
# the signal from "docker stop" itself.
ENTRYPOINT ["/usr/local/bin/cinderkv"]
