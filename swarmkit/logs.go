package main

import (
	"fmt"
	"io"
	"net/http"
	"strconv"
	"strings"
	"time"

	timetypes "github.com/docker/docker/api/types/time"
	"github.com/docker/docker/pkg/stdcopy"
	gogotypes "github.com/gogo/protobuf/types"
	"github.com/moby/swarmkit/v2/api"
)

// The log subscription outlives individual manager requests. Do not hold the
// node mutex while reading it: leave and shutdown must be able to cancel it.
func (p *peer) logs(w http.ResponseWriter, r *http.Request, kind, id string) {
	ctx := r.Context()
	p.mu.Lock()
	conn, err := p.manager(ctx)
	p.mu.Unlock()
	if err != nil {
		fail(w, 503, err)
		return
	}
	selector := &api.LogSelector{}
	var tty bool
	c := api.NewControlClient(conn)
	if kind == "services" {
		s, err := findService(ctx, c, id)
		if err != nil {
			fail(w, 404, err)
			return
		}
		selector.ServiceIDs = []string{s.ID}
		if spec := s.Spec.Task.GetContainer(); spec != nil {
			tty = spec.TTY
		}
	} else {
		id, err := taskID(ctx, c, id)
		if err != nil {
			fail(w, 404, err)
			return
		}
		t, err := c.GetTask(ctx, &api.GetTaskRequest{TaskID: id})
		if err != nil {
			fail(w, 404, err)
			return
		}
		selector.TaskIDs = []string{id}
		if spec := t.Task.Spec.GetContainer(); spec != nil {
			tty = spec.TTY
		}
	}
	opts := &api.LogSubscriptionOptions{Follow: param(r, "follow")}
	if param(r, "stdout") {
		opts.Streams = append(opts.Streams, api.LogStreamStdout)
	}
	if param(r, "stderr") {
		opts.Streams = append(opts.Streams, api.LogStreamStderr)
	}
	if len(opts.Streams) == 0 {
		fail(w, 400, fmt.Errorf("select stdout or stderr"))
		return
	}
	q := r.URL.Query()
	if tail := q.Get("tail"); tail != "" && tail != "all" {
		n, err := strconv.ParseInt(tail, 10, 63)
		if err != nil || n < 0 {
			fail(w, 400, fmt.Errorf("invalid tail"))
			return
		}
		opts.Tail = -(n + 1)
	}
	if since := q.Get("since"); since != "" {
		sec, nsec, err := timetypes.ParseTimestamps(since, 0)
		if err != nil {
			fail(w, 400, err)
			return
		}
		opts.Since, err = gogotypes.TimestampProto(time.Unix(sec, nsec))
		if err != nil {
			fail(w, 400, err)
			return
		}
	}
	stream, err := api.NewLogsClient(conn).SubscribeLogs(ctx, &api.SubscribeLogsRequest{Selector: selector, Options: opts})
	if err != nil {
		fail(w, 500, err)
		return
	}
	w.Header().Set("Content-Type", "application/vnd.docker.raw-stream")
	w.WriteHeader(200)
	flush := http.NewResponseController(w)
	_ = flush.Flush()
	for {
		batch, err := stream.Recv()
		if err != nil {
			// Only the end of the stream is a complete log. Report the rest
			// to the client, unless it left or this node is stopping.
			if err != io.EOF && ctx.Err() == nil {
				text := []byte("Error grabbing logs: " + err.Error() + "\n")
				if tty {
					_, _ = w.Write(text)
				} else {
					_, _ = stdcopy.NewStdWriter(w, stdcopy.Systemerr).Write(text)
				}
				_ = flush.Flush()
			}
			return
		}
		for _, line := range batch.Messages {
			var prefix strings.Builder
			if param(r, "timestamps") {
				at, err := gogotypes.TimestampFromProto(line.Timestamp)
				if err != nil {
					return
				}
				prefix.WriteString(at.UTC().Format("2006-01-02T15:04:05.000000000Z07:00") + " ")
			}
			if param(r, "details") {
				// The worker's own attributes come first; the context IDs are authoritative.
				for _, attr := range line.Attrs {
					if !strings.HasPrefix(attr.Key, "com.docker.swarm.") {
						fmt.Fprintf(&prefix, "%s=%s,", attr.Key, attr.Value)
					}
				}
				fmt.Fprintf(&prefix, "com.docker.swarm.node.id=%s,com.docker.swarm.service.id=%s,com.docker.swarm.task.id=%s ", line.Context.NodeID, line.Context.ServiceID, line.Context.TaskID)
			}
			data := append([]byte(prefix.String()), line.Data...)
			if tty {
				_, err = w.Write(data)
			} else {
				_, err = stdcopy.NewStdWriter(w, stdcopy.StdType(line.Stream)).Write(data)
			}
			if err != nil {
				return
			}
		}
		if err := flush.Flush(); err != nil {
			return
		}
	}
}
