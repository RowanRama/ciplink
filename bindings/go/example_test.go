package ciplink_test

import (
	"context"
	"errors"
	"fmt"
	"log"
	"time"

	ciplink "github.com/RowanRama/ciplink/bindings/go"
)

// Reads and writes Logix tags. A failed tag is data on its result; a failed call is an error.
func ExampleNewLogix() {
	plc, err := ciplink.NewLogix("192.0.2.10", ciplink.LogixOptions{})
	if err != nil {
		log.Fatal(err)
	}
	defer plc.Close()
	if err := plc.Open(); err != nil {
		log.Fatal(err) // errors.Is(err, ciplink.StatusComm) for a refused connection
	}
	ctx, cancel := context.WithTimeout(context.Background(), 5*time.Second)
	defer cancel()
	tags, err := plc.Read(ctx, "Counter", "Tank.Level")
	if err != nil {
		log.Fatal(err)
	}
	for _, t := range tags {
		if errors.Is(t.Err(), ciplink.KindNotFound) {
			fmt.Println(t.Name, "does not exist")
		} else if t.OK() {
			fmt.Println(t.Name, "=", t.Value)
		}
	}
	_, err = plc.Write(ctx, ciplink.WriteItem{Tag: "Counter", Value: 0}, ciplink.WriteItem{Tag: "Tank.Setpoint", Value: 75.5})
	if err != nil {
		log.Fatal(err)
	}
}

// Receives the changes of two tags every 100 ms, and the link's events, until the context ends.
func ExampleDriver_Subscribe() {
	plc, err := ciplink.NewLogix("192.0.2.10", ciplink.LogixOptions{})
	if err != nil {
		log.Fatal(err)
	}
	defer plc.Close()
	events, _ := plc.ConnectionEvents() // before Open, to see the first "connected"
	if err := plc.Open(); err != nil {
		log.Fatal(err)
	}
	sub, err := plc.Subscribe([]string{"Counter", "Tank.Level"}, ciplink.SubscribeOptions{Interval: 100 * time.Millisecond})
	if err != nil {
		log.Fatal(err)
	}
	defer sub.Close()
	ctx, cancel := context.WithTimeout(context.Background(), time.Minute)
	defer cancel()
	for {
		select {
		case batch, open := <-sub.C:
			if !open {
				log.Println("subscription ended:", sub.Err())
				return
			}
			for _, t := range batch.Tags {
				fmt.Println(t)
			}
		case e := <-events:
			fmt.Println("link:", e.Kind, e.Error)
		case <-ctx.Done():
			return
		}
	}
}

// Sends the library's log, the hex dump of every frame included, to the standard logger.
func ExampleSetLogHandler() {
	err := ciplink.SetLogHandler(ciplink.LogDebug, func(r ciplink.LogRecord) {
		log.Printf("%s %s: %s", r.Level, r.Target, r.Message)
	})
	if err != nil {
		log.Fatal(err)
	}
	defer ciplink.SetLogHandler(ciplink.LogOff, nil)
	plc, err := ciplink.NewModbus("tcp://192.0.2.20", ciplink.ModbusOptions{SessionOptions: ciplink.SessionOptions{HexDump: true}})
	if err != nil {
		log.Fatal(err)
	}
	defer plc.Close()
}
