package main

import "strings"

// Match the daemon's dotted byte glob without recursive backtracking.
func matchesPattern(pattern, event string) bool {
	if prefix, ok := strings.CutSuffix(pattern, ".**"); ok && prefix == event {
		return true
	}
	match := make([]bool, len(event)+1)
	match[0] = true
	for i := 0; i < len(pattern); i++ {
		c := pattern[i]
		if c == '*' {
			deep := i+1 < len(pattern) && pattern[i+1] == '*'
			if deep {
				i++
			}
			for j := 1; j < len(match); j++ {
				match[j] = match[j] || (match[j-1] && (deep || event[j-1] != '.'))
			}
		} else {
			for j := len(event); j > 0; j-- {
				match[j] = match[j-1] && (c == event[j-1] || (c == '?' && event[j-1] != '.'))
			}
			match[0] = false
		}
	}
	return match[len(event)]
}
