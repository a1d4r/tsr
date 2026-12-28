/* server send|receive FILE PORT: one uTP connection served by libutp, over IPv4.
 *
 * Its own ucat stalls when it listens and sends: libutp never tells a socket that could not write
 * before the first data came that it can now. */

#include <errno.h>
#include <fcntl.h>
#include <netinet/in.h>
#include <poll.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/mman.h>
#include <sys/stat.h>
#include <unistd.h>
#include <utp.h>

static int sock, out = -1, done;
static char *data;
static size_t length, sent;
static utp_socket *peer;

static void push(void)
{
	while (peer && data && sent < length) {
		ssize_t n = utp_write(peer, data + sent, length - sent);
		if (n <= 0)
			return;
		sent += n;
		if (sent == length)
			utp_shutdown(peer, SHUT_WR);
	}
}

static uint64 on_sendto(utp_callback_arguments *a)
{
	sendto(sock, a->buf, a->len, 0, a->address, a->address_len);
	return 0;
}

static uint64 on_accept(utp_callback_arguments *a)
{
	peer = a->socket;
	return 0;
}

static uint64 on_read(utp_callback_arguments *a)
{
	if (out >= 0 && write(out, a->buf, a->len) != (ssize_t)a->len) {
		perror("write");
		exit(1);
	}
	utp_read_drained(a->socket);
	return 0;
}

static uint64 on_state(utp_callback_arguments *a)
{
	if (a->state == UTP_STATE_WRITABLE)
		push();
	if (a->state == UTP_STATE_EOF)
		utp_close(a->socket);
	if (a->state == UTP_STATE_DESTROYING)
		done = 1;
	return 0;
}

static uint64 on_error(utp_callback_arguments *a)
{
	fprintf(stderr, "libutp: %s\n", utp_error_code_names[a->error_code]);
	utp_close(a->socket);
	peer = NULL;
	return 0;
}

int main(int argc, char **argv)
{
	static unsigned char packet[65536];
	struct sockaddr_in at = { .sin_family = AF_INET };
	int buffer = 4 << 20;
	utp_context *context = utp_init(2);

	if (argc != 4)
		return 2;
	if (!strcmp(argv[1], "send")) {
		struct stat stat;
		int file = open(argv[2], O_RDONLY);
		if (file < 0 || fstat(file, &stat))
			return perror(argv[2]), 1;
		length = stat.st_size;
		data = mmap(NULL, length, PROT_READ, MAP_PRIVATE, file, 0);
	} else {
		out = open(argv[2], O_WRONLY | O_CREAT | O_TRUNC, 0644);
	}
	at.sin_port = htons(atoi(argv[3]));
	sock = socket(AF_INET, SOCK_DGRAM, 0);
	setsockopt(sock, SOL_SOCKET, SO_RCVBUF, &buffer, sizeof buffer);
	if (bind(sock, (struct sockaddr *)&at, sizeof at))
		return perror("bind"), 1;
	utp_set_callback(context, UTP_SENDTO, on_sendto);
	utp_set_callback(context, UTP_ON_ACCEPT, on_accept);
	utp_set_callback(context, UTP_ON_READ, on_read);
	utp_set_callback(context, UTP_ON_STATE_CHANGE, on_state);
	utp_set_callback(context, UTP_ON_ERROR, on_error);
	while (!done) {
		struct pollfd ready = { .fd = sock, .events = POLLIN };
		poll(&ready, 1, 100);
		for (;;) {
			struct sockaddr_in from;
			socklen_t size = sizeof from;
			ssize_t n = recvfrom(sock, packet, sizeof packet, MSG_DONTWAIT,
					     (struct sockaddr *)&from, &size);
			if (n < 0) {
				utp_issue_deferred_acks(context);
				break;
			}
			utp_process_udp(context, packet, n, (struct sockaddr *)&from, size);
		}
		push();
		utp_check_timeouts(context);
	}
	return 0;
}
