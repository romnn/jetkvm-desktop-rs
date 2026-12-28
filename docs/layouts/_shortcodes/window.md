{{- /* The Markdown copy has the light picture. */ -}}
![{{ .Get 1 }}]({{ printf "screenshots/%s-light.png" (.Get 0) | absURL }})
