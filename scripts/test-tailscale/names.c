// For the emulator in the scenarios `far` and `far-blocked`: every name is this computer, but it takes a
// while to find out.
#define _GNU_SOURCE
#include <arpa/inet.h>
#include <netdb.h>
#include <stdlib.h>
#include <string.h>
#include <unistd.h>

int getaddrinfo(const char *name, const char *service, const struct addrinfo *hints, struct addrinfo **out) {
    (void)service;
    usleep(name && strstr(name, ".test") ? 30000 + (unsigned)rand() % 120000 : 15000);
    struct { struct addrinfo info; struct sockaddr_in address; } *all = calloc(1, sizeof *all);
    all->address.sin_family = AF_INET;
    all->address.sin_addr.s_addr = htonl(INADDR_LOOPBACK);
    all->info.ai_family = AF_INET;
    all->info.ai_socktype = hints ? hints->ai_socktype : SOCK_STREAM;
    all->info.ai_addrlen = sizeof all->address;
    all->info.ai_addr = (struct sockaddr *)&all->address;
    *out = &all->info;
    return 0;
}

void freeaddrinfo(struct addrinfo *info) { free(info); }
