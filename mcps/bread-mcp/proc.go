package main

import (
	"os"
	"path/filepath"
	"strings"
)

func processRunning(name string) bool {
	paths, _ := filepath.Glob("/proc/[0-9]*/comm")
	for _, path := range paths {
		if data, err := os.ReadFile(path); err == nil && strings.TrimSuffix(string(data), "\n") == name {
			return true
		}
	}
	return false
}
