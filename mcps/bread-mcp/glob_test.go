package main

import "testing"

func TestGlob(t *testing.T) {
	for _, c := range []struct {
		pattern, event string
		want           bool
	}{
		{"bread.**", "bread", true}, {"bread.*", "bread.foo.bar", false}, {"bread.**", "bread.foo.bar", true}, {"bread.?", "bread..", false}, {"bread.?.*", "bread.x.changed", true},
	} {
		if matchesPattern(c.pattern, c.event) != c.want {
			t.Error(c)
		}
	}
}
