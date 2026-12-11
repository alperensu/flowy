"""Tüm v3 konseptlerini üret: python build.py [slug...]"""
import sys
import wm
import concepts

word = wm.Wordmark(wght=600)
for c in concepts.CONCEPTS:
    if len(sys.argv) > 1 and c.slug not in sys.argv[1:]:
        continue
    c.build(word)
    print("ok", c.slug)
