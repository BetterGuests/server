package objectstore

import (
	"bytes"
	"context"
	"fmt"
	"io"
	"net/url"
	"os"
	"strconv"
	"strings"
	"time"

	"github.com/minio/minio-go/v7"
	"github.com/minio/minio-go/v7/pkg/credentials"
)

type S3Store struct {
	client *minio.Client
	bucket string
}

func ConfigFromLookup(lookup func(string) string) (Config, bool, error) {
	config := Config{
		Endpoint:        strings.TrimSpace(lookup("S3_ENDPOINT")),
		Bucket:          strings.TrimSpace(lookup("S3_BUCKET")),
		Region:          strings.TrimSpace(lookup("S3_REGION")),
		AccessKeyID:     strings.TrimSpace(lookup("S3_ACCESS_KEY_ID")),
		SecretAccessKey: strings.TrimSpace(lookup("S3_SECRET_ACCESS_KEY")),
		PathStyle:       strings.EqualFold(strings.TrimSpace(lookup("S3_URL_STYLE")), "path"),
	}
	values := []string{config.Endpoint, config.Bucket, config.AccessKeyID, config.SecretAccessKey}
	filled := 0
	for _, value := range values {
		if value != "" {
			filled++
		}
	}
	if filled == 0 {
		return Config{}, false, nil
	}
	if filled != len(values) {
		return Config{}, false, fmt.Errorf("S3_ENDPOINT, S3_BUCKET, S3_ACCESS_KEY_ID and S3_SECRET_ACCESS_KEY must all be set together")
	}
	if config.Region == "" {
		config.Region = "auto"
	}
	endpoint := config.Endpoint
	config.UseSSL = true
	if parsed, err := url.Parse(endpoint); err == nil && parsed.Host != "" {
		config.UseSSL = parsed.Scheme != "http"
		config.Endpoint = parsed.Host
	}
	return config, true, nil
}

func NewFromEnv() (Store, error) {
	config, enabled, err := ConfigFromLookup(os.Getenv)
	if err != nil {
		return nil, err
	}
	if !enabled {
		return nil, nil
	}
	return NewS3Store(config)
}

func NewS3Store(config Config) (*S3Store, error) {
	lookup := minio.BucketLookupDNS
	if config.PathStyle {
		lookup = minio.BucketLookupPath
	}
	client, err := minio.New(config.Endpoint, &minio.Options{
		Creds:        credentials.NewStaticV4(config.AccessKeyID, config.SecretAccessKey, ""),
		Secure:       config.UseSSL,
		Region:       config.Region,
		BucketLookup: lookup,
	})
	if err != nil {
		return nil, fmt.Errorf("create storage client: %w", err)
	}
	return &S3Store{client: client, bucket: config.Bucket}, nil
}

func (store *S3Store) PresignUpload(ctx context.Context, key, contentType string, sizeBytes int64, expires time.Duration) (string, error) {
	if sizeBytes <= 0 {
		return "", fmt.Errorf("presign put: size must be positive")
	}
	headers := make(map[string][]string)
	headers["Content-Type"] = []string{contentType}
	headers["Content-Length"] = []string{strconv.FormatInt(sizeBytes, 10)}
	signed, err := store.client.PresignHeader(ctx, "PUT", store.bucket, key, expires, nil, headers)
	if err != nil {
		return "", fmt.Errorf("presign put: %w", err)
	}
	return signed.String(), nil
}

func (store *S3Store) PresignDownload(ctx context.Context, key string, expires time.Duration) (string, error) {
	signed, err := store.client.PresignedGetObject(ctx, store.bucket, key, expires, nil)
	if err != nil {
		return "", fmt.Errorf("presign get: %w", err)
	}
	return signed.String(), nil
}

func (store *S3Store) PresignCacheableDownload(ctx context.Context, key string, expires time.Duration) (string, error) {
	overrides := url.Values{}
	overrides.Set("response-cache-control", fmt.Sprintf("private, max-age=%d", int(expires.Seconds())))
	signed, err := store.client.PresignedGetObject(ctx, store.bucket, key, expires, overrides)
	if err != nil {
		return "", fmt.Errorf("presign cacheable get: %w", err)
	}
	return signed.String(), nil
}

func (store *S3Store) Stat(ctx context.Context, key string) (Info, error) {
	info, err := store.client.StatObject(ctx, store.bucket, key, minio.StatObjectOptions{})
	if err != nil {
		return Info{}, fmt.Errorf("stat object: %w", err)
	}
	head, err := store.readHead(ctx, key)
	if err != nil {
		return Info{}, err
	}
	contentType := info.ContentType
	if !contentMatches(head, contentType) {
		contentType = unknownContentType
	}
	return Info{Size: info.Size, ContentType: contentType}, nil
}

func (store *S3Store) readHead(ctx context.Context, key string) ([]byte, error) {
	options := minio.GetObjectOptions{}
	if err := options.SetRange(0, sniffBytes-1); err != nil {
		return nil, fmt.Errorf("read object head: %w", err)
	}
	object, err := store.client.GetObject(ctx, store.bucket, key, options)
	if err != nil {
		return nil, fmt.Errorf("read object head: %w", err)
	}
	defer object.Close()
	head, err := io.ReadAll(io.LimitReader(object, sniffBytes))
	if err != nil {
		return nil, fmt.Errorf("read object head: %w", err)
	}
	return head, nil
}

func (store *S3Store) Remove(ctx context.Context, key string) error {
	if err := store.client.RemoveObject(ctx, store.bucket, key, minio.RemoveObjectOptions{}); err != nil {
		return fmt.Errorf("remove object: %w", err)
	}
	return nil
}

func (store *S3Store) Read(ctx context.Context, key string, maxBytes int64) ([]byte, error) {
	object, err := store.client.GetObject(ctx, store.bucket, key, minio.GetObjectOptions{})
	if err != nil {
		return nil, fmt.Errorf("get object: %w", err)
	}
	defer func() { _ = object.Close() }()
	data, err := io.ReadAll(io.LimitReader(object, maxBytes+1))
	if err != nil {
		return nil, fmt.Errorf("read object: %w", err)
	}
	if int64(len(data)) > maxBytes {
		return nil, fmt.Errorf("object is larger than %d bytes", maxBytes)
	}
	return data, nil
}

func (store *S3Store) Write(ctx context.Context, key, contentType string, data []byte) error {
	_, err := store.client.PutObject(ctx, store.bucket, key, bytes.NewReader(data), int64(len(data)),
		minio.PutObjectOptions{ContentType: contentType})
	if err != nil {
		return fmt.Errorf("put object: %w", err)
	}
	return nil
}
