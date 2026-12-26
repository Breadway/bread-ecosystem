package main

import (
	"net/http"
	"net/http/httptest"
	"strings"
	"testing"
)

func TestAllRoutesRequireToken(t *testing.T) {
	token := strings.Repeat("a", 32)
	handler := authenticated(token, http.HandlerFunc(func(w http.ResponseWriter, _ *http.Request) { w.WriteHeader(204) }))
	for _, route := range []string{"/sse", "/message"} {
		for header, expected := range map[string]int{"": 401, "Bearer wrong": 401, "Bearer " + token: 204} {
			r := httptest.NewRequest("POST", route, nil)
			r.Header.Set("Authorization", header)
			w := httptest.NewRecorder()
			handler.ServeHTTP(w, r)
			if w.Code != expected {
				t.Error(route, w.Code)
			}
		}
	}
}
