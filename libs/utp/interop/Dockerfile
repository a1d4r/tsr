FROM debian:13-slim
RUN apt-get update && apt-get install -y --no-install-recommends \
	ca-certificates ethtool g++ git iproute2 make procps python3-libtorrent
RUN git clone https://github.com/bittorrent/libutp /libutp && cd /libutp && \
	git checkout -q 2b364cbb0650bdab64a5de2abb4518f9f228ec44 && make -j3 libutp.a
COPY server.c /libutp/
RUN cd /libutp && gcc -O2 -DPOSIX -I. -o /usr/local/bin/server server.c libutp.a -lstdc++ -lrt
